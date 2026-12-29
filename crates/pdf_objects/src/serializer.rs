use std::collections::BTreeMap;
use std::io::Write;

use crate::error::PdfResult;
use crate::limits::{Limit, allows, charge, charge_save, demand, grow};
use crate::parser::MAX_OBJECT_NUMBER;
use crate::stream::{FlateEncoder, flate_encode};
use crate::token::is_delimiter;
use crate::types::{ObjectRef, PdfDictionary, PdfFile, PdfObject, PdfString, PdfValue, XrefForm};

/// Maximum number of compressible objects packed into a single
/// `Type /ObjStm` container. Real-world writers typically split between
/// 50 and 100 members per stream; staying near the lower end keeps each
/// stream's decompressed size bounded for readers with conservative
/// per-object memory budgets.
const OBJSTM_CHUNK_SIZE: usize = 100;

/// How many rows for numbers without an object a cross-reference table may
/// hold before it is split into subsections. ISO 32000-1 §7.5.4 wants one
/// subsection from 0 on in a file without updates, so gaps are filled as a
/// rule. Past this many rows (2 MB) the size of the table would follow the
/// highest number in the file, which the file chooses, and no longer its
/// objects. Renderers take subsections, as every updated file has them. The
/// limit is not lower because of qpdf 12, which passes over an object whose
/// number is above a third of the file size.
const MAX_FREE_ROWS: usize = 100_000;

/// The subsections of a table with these rows, as first number and count, in
/// a file of `/Size` `size`.
fn xref_subsections(rows: &BTreeMap<u32, XrefRow>, size: u32) -> Vec<(u32, u32)> {
    if (size as usize).saturating_sub(rows.len()) <= MAX_FREE_ROWS {
        return vec![(0, size)];
    }
    let mut subsections: Vec<(u32, u32)> = Vec::new();
    for number in rows.keys() {
        match subsections.last_mut() {
            Some((first, count)) if *first + *count == *number => *count += 1,
            _ => subsections.push((*number, 1)),
        }
    }
    subsections
}

pub fn serialize_pdf(file: &PdfFile) -> Vec<u8> {
    match file.xref_form {
        XrefForm::Stream if has_numbers_for_streams(file) => serialize_with_xref_stream(file),
        // The classic form adds no object, so it holds a document that has no
        // number left for the streams of the other.
        XrefForm::Classic | XrefForm::Stream => serialize_classic(file),
    }
}

/// Whether the object streams and the cross-reference stream can be numbered
/// after the last object without passing the highest number a reader takes.
fn has_numbers_for_streams(file: &PdfFile) -> bool {
    let added = file.objects.len().div_ceil(OBJSTM_CHUNK_SIZE) + 1;
    file.max_object_number as usize + added <= MAX_OBJECT_NUMBER as usize
}

/// What compressing a byte costs, in shares of a step.
const PACKED_BYTES_PER_STEP: usize = 8;

/// Pays for writing `file`, before anything is written. The streams are left
/// out: they are copied as they are, and [`Limit::FileBytes`] bounds them.
///
/// A byte of a string can take four in the file, and one of a name three, so a
/// document that fits into memory need not do so when it is written. An apply
/// asks this too: its result has to be one that can be saved, and opened again.
pub fn charge_for_saving(file: &PdfFile) -> PdfResult<()> {
    let packs = file.xref_form == XrefForm::Stream && has_numbers_for_streams(file);
    let of_dictionary =
        |dictionary: &PdfDictionary| dictionary.iter().map(written_entry).fold([0; 2], add);
    let mut direct = of_dictionary(&file.trailer)[0];
    let (mut packed, mut compressed, mut data) = (0usize, 0usize, 0usize);
    for (object_ref, object) in file.objects.iter() {
        match object {
            PdfObject::Value(value) => {
                let [written, held] = written_length(value);
                if packs && is_packed(*object_ref, value) {
                    packed = packed.saturating_add(written);
                    // The digits that stand for a byte are compressed to little
                    // more than that byte.
                    compressed = compressed.saturating_add(written.min(held.saturating_mul(2)));
                } else {
                    direct = direct.saturating_add(written);
                }
            }
            PdfObject::Stream(stream) => {
                direct = direct.saturating_add(of_dictionary(&stream.dict)[0]);
                data = data.saturating_add(stream.data.len());
            }
        }
    }
    let direct_or_compressed = direct.saturating_add(compressed);
    charge_save(packed / PACKED_BYTES_PER_STEP + direct_or_compressed / 32)?;
    charge(Limit::Memory, direct_or_compressed)?;

    // Whoever opens the file has the same limits. The lengths above are the
    // most that can be, so they are measured before they refuse anything.
    let measured = |is_wanted: &dyn Fn(ObjectRef, &PdfValue) -> bool| {
        let mut length = 0;
        for (object_ref, object) in file.objects.iter() {
            if let PdfObject::Value(value) = object
                && is_wanted(*object_ref, value)
            {
                write_packed(&[(*object_ref, value)], &mut |_| {}, &mut |end| {
                    length += end
                });
            }
        }
        length
    };
    if !allows(Limit::DecodedBytes, packed) {
        demand(Limit::DecodedBytes, measured(&is_packed))?;
    }
    if !allows(Limit::FileBytes, data.saturating_add(direct)) {
        let written = measured(&|object_ref, value| !(packs && is_packed(object_ref, value)));
        demand(Limit::FileBytes, data.saturating_add(written))?;
    }
    Ok(())
}

/// Whether an object goes into an object stream in a file that has them.
fn is_packed(object_ref: ObjectRef, value: &PdfValue) -> bool {
    object_ref.generation == 0 && !must_stay_direct(value)
}

fn add([a, b]: [usize; 2], [c, d]: [usize; 2]) -> [usize; 2] {
    [a.saturating_add(c), b.saturating_add(d)]
}

/// How long a value is in the file, and how long the bytes it stands for are.
/// Numbers count as the longest of their kind.
fn written_length(value: &PdfValue) -> [usize; 2] {
    const NUMBER: usize = 24;
    match value {
        PdfValue::Name(name) => written_name(name),
        PdfValue::String(string) => [escaped_length(string), 2 + string.0.len()],
        PdfValue::Array(values) => values
            .iter()
            .map(|value| add(written_length(value), [1; 2]))
            .fold([2; 2], add),
        PdfValue::Dictionary(entries) => entries.iter().map(written_entry).fold([4; 2], add),
        // One of 10^300 has all its digits.
        PdfValue::Number(number) if number.abs() > 1e15 => [NUMBER + 300; 2],
        _ => [NUMBER; 2],
    }
}

/// How long a string is in the file, with its parentheses.
pub fn escaped_length(string: &PdfString) -> usize {
    let written = string.0.iter().map(|byte| ESCAPES[usize::from(*byte)].1);
    2 + written.map(usize::from).sum::<usize>()
}

fn written_entry((key, value): (&String, &PdfValue)) -> [usize; 2] {
    add(add(written_name(key), written_length(value)), [2; 2])
}

fn written_name(name: &str) -> [usize; 2] {
    [1 + 3 * name.len(), 1 + name.len()]
}

/// Room for the whole file. The streams can be most of the memory there is, and
/// a list that doubles as it grows would ask for three times as much.
fn output_for(file: &PdfFile) -> Vec<u8> {
    const BYTES_PER_OBJECT: usize = 256;
    let lengths = file.objects.values().map(|object| match object {
        PdfObject::Stream(stream) => stream.data.len(),
        PdfObject::Value(_) => 0,
    });
    Vec::with_capacity(lengths.sum::<usize>() + file.objects.len() * BYTES_PER_OBJECT)
}

/// Where values are written: a list of bytes, which is emptied into `drain`
/// whenever it has become long. Without one it holds everything.
struct Output<'o> {
    bytes: &'o mut Vec<u8>,
    drain: Option<Drain<'o>>,
}

type Drain<'o> = &'o mut dyn FnMut(&mut Vec<u8>);

impl Output<'_> {
    /// Called often enough that little is written between two calls.
    fn make_room(&mut self) {
        const MOST_HELD: usize = 1 << 16;
        match &mut self.drain {
            Some(drain) if self.bytes.len() >= MOST_HELD => drain(self.bytes),
            _ => {}
        }
    }
}

/// Writes the values of `chunk` one after the other, with a space behind each,
/// through a buffer that `drain` empties. Hands `after` the number of bytes
/// written so far, once behind each value.
fn write_packed(
    chunk: &[(ObjectRef, &PdfValue)],
    drain: &mut dyn FnMut(&[u8]),
    after: &mut dyn FnMut(usize),
) {
    let mut total = 0;
    let mut buffer = Vec::new();
    let mut empty = |buffer: &mut Vec<u8>| {
        total += buffer.len();
        drain(buffer);
        buffer.clear();
        total
    };
    for (_, value) in chunk {
        let mut output = Output {
            bytes: &mut buffer,
            drain: Some(&mut |bytes| _ = empty(bytes)),
        };
        write_value(&mut output, value);
        buffer.push(b' ');
        after(empty(&mut buffer));
    }
}

fn serialize_classic(file: &PdfFile) -> Vec<u8> {
    let mut output = output_for(file);
    output.extend_from_slice(
        format!("%PDF-{}\n%\u{00FF}\u{00FF}\u{00FF}\u{00FF}\n", file.version).as_bytes(),
    );

    let mut rows = BTreeMap::new();
    for (object_ref, object) in file.objects.iter() {
        let row = XrefRow::Direct {
            offset: output.len(),
            generation: object_ref.generation,
        };
        rows.insert(object_ref.object_number, row);
        write_indirect_object(&mut output, *object_ref, object);
    }
    // 0 heads the list of free objects (§7.5.4).
    rows.insert(0, XrefRow::Free);

    let startxref = output.len();
    let size = file.max_object_number + 1;
    output.extend_from_slice(b"xref\n");
    for (first, count) in xref_subsections(&rows, size) {
        output.extend_from_slice(format!("{first} {count}\n").as_bytes());
        for object_number in first..first + count {
            if let Some(XrefRow::Direct { offset, generation }) = rows.get(&object_number) {
                output.extend_from_slice(format!("{offset:010} {generation:05} n \n").as_bytes());
            } else {
                output.extend_from_slice(b"0000000000 65535 f \n");
            }
        }
    }

    let mut trailer = file.trailer.clone();
    trailer.insert("Size".to_string(), PdfValue::Integer(size as i64));
    trailer.remove("Prev");
    trailer.remove("XRefStm");
    output.extend_from_slice(b"trailer\n");
    append_dictionary(&mut output, &trailer);
    output.extend_from_slice(format!("\nstartxref\n{startxref}\n%%EOF\n").as_bytes());
    output
}

/// One row of the cross-reference stream. Mirrors the parsed
/// `XrefEntry` shape but with explicit byte offsets needed only at
/// emit time.
#[derive(Debug, Clone, Copy)]
enum XrefRow {
    Free,
    Direct { offset: usize, generation: u16 },
    InObjStm { stream_objnum: u32, index: u32 },
}

/// The data of a freshly-built `Type /ObjStm` container.
struct PackedObjStm {
    body: Vec<u8>,
    first: usize,
    members: usize,
}

/// Nesting depth `must_stay_direct` will descend before giving up and
/// answering "keep it direct". `PdfValue` is a tree (an indirect
/// reference is a leaf `PdfValue::Reference`, not an owned child), so
/// recursion always terminates; this cap only bounds stack use against a
/// pathologically nested hostile document. Real dictionaries nest a
/// handful of levels.
const MUST_STAY_DIRECT_MAX_DEPTH: u32 = 32;

/// True for a value that must be emitted as its own direct indirect
/// object rather than packed into a `/Type /ObjStm` container: a
/// signature dictionary's `/ByteRange` has to bracket the literal bytes
/// of its own `/Contents`, which a compressed object stream makes
/// impossible (ISO 32000-1 §7.5.7).
///
/// Matches a dictionary carrying `/ByteRange`, or `/Type /Sig`, or
/// `/Type /DocTimeStamp`, **at any nesting depth** within the value. The
/// search descends into dictionary values and array elements because a
/// signature dictionary can appear inline inside its parent (an AcroForm
/// field with a direct `/V << /Type /Sig /ByteRange [...] >>` rather than
/// a reference); packing that parent would bury the `/ByteRange` inside
/// an ObjStm just the same. It does not follow `PdfValue::Reference`: a
/// referenced signature dictionary is its own object and is caught on its
/// own pass through the partition loop.
///
/// The guard is unconditional and independent of any redaction policy: it
/// never makes a document worse, and it keeps a document that is merely
/// saved (no plan applied) structurally legal even though its signature
/// digests are broken regardless. It is deliberately over-inclusive. A
/// false positive costs a few bytes (the object is emitted directly,
/// which is always legal); a false negative costs a structurally illegal
/// file. Every ambiguous case therefore answers true, including depth
/// exhaustion.
fn must_stay_direct(value: &PdfValue) -> bool {
    must_stay_direct_within(value, MUST_STAY_DIRECT_MAX_DEPTH)
}

fn must_stay_direct_within(value: &PdfValue, depth_budget: u32) -> bool {
    let Some(remaining) = depth_budget.checked_sub(1) else {
        // Out of budget: fail toward "direct", which is always legal.
        return true;
    };
    match value {
        PdfValue::Dictionary(dictionary) => {
            if dictionary.contains_key("ByteRange") {
                return true;
            }
            if matches!(
                dictionary.get("Type"),
                Some(PdfValue::Name(name)) if name == "Sig" || name == "DocTimeStamp"
            ) {
                return true;
            }
            dictionary
                .values()
                .any(|nested| must_stay_direct_within(nested, remaining))
        }
        PdfValue::Array(values) => values
            .iter()
            .any(|nested| must_stay_direct_within(nested, remaining)),
        _ => false,
    }
}

fn serialize_with_xref_stream(file: &PdfFile) -> Vec<u8> {
    // 1. Partition: PdfObject::Stream stays as a direct indirect object;
    //    PdfObject::Value with generation 0 is eligible for ObjStm
    //    packing; PdfObject::Value with generation != 0 also stays direct
    //    (cannot be inside an ObjStm per ISO 32000-1 §7.5.7), and so does
    //    any signature-shaped value (see `must_stay_direct`).
    let mut direct: Vec<(ObjectRef, &PdfObject)> = Vec::new();
    let mut compressible: Vec<(ObjectRef, &PdfValue)> = Vec::new();
    for (object_ref, object) in file.objects.iter() {
        match object {
            PdfObject::Value(value) if is_packed(*object_ref, value) => {
                compressible.push((*object_ref, value));
            }
            _ => direct.push((*object_ref, object)),
        }
    }

    // 2. Compressible objects go into one or more ObjStm containers, with
    //    fresh object numbers from `max_object_number + 1`, and the xref
    //    stream comes after them.
    let first_container = file.max_object_number + 1;
    let containers = compressible.len().div_ceil(OBJSTM_CHUNK_SIZE) as u32;
    let xref_stream_objnum = first_container + containers;
    let xref_size = xref_stream_objnum + 1;

    // 3. Emit header + direct objects + ObjStm containers, capturing
    //    each object's byte offset.
    let mut output = output_for(file);
    output.extend_from_slice(
        format!("%PDF-{}\n%\u{00FF}\u{00FF}\u{00FF}\u{00FF}\n", file.version).as_bytes(),
    );

    // 4. Collect the xref rows on the way, one for each object there is.
    let mut rows = BTreeMap::new();
    let mut max_offset = 0;
    for (object_ref, object) in &direct {
        max_offset = output.len();
        let row = XrefRow::Direct {
            offset: max_offset,
            generation: object_ref.generation,
        };
        rows.insert(object_ref.object_number, row);
        write_indirect_object(&mut output, *object_ref, object);
    }
    // One container after the other, so that no two are held at once.
    for (container, chunk) in (first_container..).zip(compressible.chunks(OBJSTM_CHUNK_SIZE)) {
        max_offset = output.len();
        let row = XrefRow::Direct {
            offset: max_offset,
            generation: 0,
        };
        rows.insert(container, row);
        write_objstm_container(&mut output, container, &pack_objstm_chunk(chunk));
        for (index, (member_ref, _)) in chunk.iter().enumerate() {
            let row = XrefRow::InObjStm {
                stream_objnum: container,
                index: index as u32,
            };
            rows.insert(member_ref.object_number, row);
        }
    }
    rows.insert(0, XrefRow::Free);
    // The xref stream is not in its own table: `startxref` leads to it.
    rows.insert(xref_stream_objnum, XrefRow::Free);

    // 5. Pick widths and serialize entry table.
    let most_members = compressible.len().min(OBJSTM_CHUNK_SIZE) as u32;
    let max_member_index = most_members.max(file.max_object_number);
    // Field 2 also holds the container number of a packed object, and field 3
    // the generation of a direct one.
    let max_container = if containers == 0 {
        0
    } else {
        xref_stream_objnum - 1
    };
    let max_generation = direct.iter().map(|(r, _)| r.generation).max().unwrap_or(0);
    let widths = xref_entry_widths(
        max_offset.max(max_container as usize),
        max_member_index.max(u32::from(max_generation)),
    );
    let subsections = xref_subsections(&rows, xref_size);
    let xref_data = build_xref_stream_data(&rows, &subsections, widths);

    // 6. Build the xref-stream dict (carry trailer keys minus ones we
    //    rewrite ourselves).
    let mut xref_dict = file.trailer.clone();
    for key in [
        "Prev",
        "XRefStm",
        "Encrypt",
        "Length",
        "Filter",
        "DecodeParms",
        "W",
        "Index",
        "Type",
    ] {
        xref_dict.remove(key);
    }
    xref_dict.insert("Type".to_string(), PdfValue::Name("XRef".to_string()));
    xref_dict.insert("Size".to_string(), PdfValue::Integer(xref_size as i64));
    if subsections != [(0, xref_size)] {
        // Left out where it says what a reader assumes without it (§7.5.8.2).
        let index = subsections
            .iter()
            .flat_map(|(first, count)| [*first, *count])
            .map(|number| PdfValue::Integer(i64::from(number)))
            .collect();
        xref_dict.insert("Index".to_string(), PdfValue::Array(index));
    }
    xref_dict.insert(
        "W".to_string(),
        PdfValue::Array(
            widths
                .iter()
                .map(|w| PdfValue::Integer(i64::from(*w)))
                .collect(),
        ),
    );
    xref_dict.insert(
        "Filter".to_string(),
        PdfValue::Name("FlateDecode".to_string()),
    );

    // Compress xref body with Flate to match what real producers emit.
    let compressed_xref =
        flate_encode(&xref_data).expect("flate_encode is infallible for in-memory buffers");
    xref_dict.insert(
        "Length".to_string(),
        PdfValue::Integer(compressed_xref.len() as i64),
    );

    // 7. Emit xref stream as the final object; capture its offset.
    let startxref = output.len();
    output.extend_from_slice(format!("{} 0 obj\n", xref_stream_objnum).as_bytes());
    append_dictionary(&mut output, &xref_dict);
    output.extend_from_slice(b"\nstream\n");
    output.extend_from_slice(&compressed_xref);
    output.extend_from_slice(b"\nendstream\nendobj\n");

    // 8. Trailer + EOF.
    output.extend_from_slice(format!("startxref\n{startxref}\n%%EOF\n").as_bytes());
    output
}

fn write_indirect_object(output: &mut Vec<u8>, object_ref: ObjectRef, object: &PdfObject) {
    output.extend_from_slice(
        format!(
            "{} {} obj\n",
            object_ref.object_number, object_ref.generation
        )
        .as_bytes(),
    );
    match object {
        PdfObject::Value(value) => {
            append_value(output, value);
            output.extend_from_slice(b"\nendobj\n");
        }
        PdfObject::Stream(stream) => {
            let mut dict = stream.dict.clone();
            dict.insert(
                "Length".to_string(),
                PdfValue::Integer(stream.data.len() as i64),
            );
            append_dictionary(output, &dict);
            output.extend_from_slice(b"\nstream\n");
            output.extend_from_slice(&stream.data);
            if !stream.data.ends_with(b"\n") {
                output.push(b'\n');
            }
            output.extend_from_slice(b"endstream\nendobj\n");
        }
    }
}

fn write_objstm_container(output: &mut Vec<u8>, number: u32, pack: &PackedObjStm) {
    let mut dict = PdfDictionary::new();
    dict.insert("Type".to_string(), PdfValue::Name("ObjStm".to_string()));
    dict.insert("N".to_string(), PdfValue::Integer(pack.members as i64));
    dict.insert("First".to_string(), PdfValue::Integer(pack.first as i64));
    dict.insert(
        "Filter".to_string(),
        PdfValue::Name("FlateDecode".to_string()),
    );
    dict.insert(
        "Length".to_string(),
        PdfValue::Integer(pack.body.len() as i64),
    );
    grow(output, pack.body.len());
    output.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
    append_dictionary(output, &dict);
    output.extend_from_slice(b"\nstream\n");
    output.extend_from_slice(&pack.body);
    if !pack.body.ends_with(b"\n") {
        output.push(b'\n');
    }
    output.extend_from_slice(b"endstream\nendobj\n");
}

/// The prefix "objnum1 offset1 objnum2 offset2 ..." and behind it the values
/// back-to-back. Its length is the /First entry; each value's offset is its
/// position behind it. The values are written twice, first for the offsets:
/// their text can take far more memory than they do, so it is never held as a
/// whole.
fn pack_objstm_chunk(chunk: &[(ObjectRef, &PdfValue)]) -> PackedObjStm {
    let mut ends = vec![0];
    write_packed(chunk, &mut |_| {}, &mut |end| ends.push(end));
    let mut encoder = FlateEncoder::default();
    let mut first = 0;
    for ((object_ref, _), offset) in chunk.iter().zip(&ends) {
        let row = format!("{} {offset} ", object_ref.object_number);
        first += row.len();
        encoder.push(row.as_bytes());
    }
    write_packed(chunk, &mut |bytes| encoder.push(bytes), &mut |_| {});
    PackedObjStm {
        body: encoder.finish(),
        first,
        members: chunk.len(),
    }
}

fn xref_entry_widths(max_offset: usize, max_member_index: u32) -> [u8; 3] {
    let field2 = bytes_to_fit(max_offset as u64).max(1);
    let field3 = bytes_to_fit(u64::from(max_member_index)).max(1);
    [1, field2, field3]
}

fn bytes_to_fit(value: u64) -> u8 {
    if value == 0 {
        return 1;
    }
    let mut bits = 0u32;
    let mut v = value;
    while v > 0 {
        bits += 1;
        v >>= 1;
    }
    bits.div_ceil(8) as u8
}

fn build_xref_stream_data(
    rows: &BTreeMap<u32, XrefRow>,
    subsections: &[(u32, u32)],
    widths: [u8; 3],
) -> Vec<u8> {
    let mut output = Vec::new();
    let numbers = subsections
        .iter()
        .flat_map(|(first, count)| *first..*first + *count);
    for number in numbers {
        match rows.get(&number).unwrap_or(&XrefRow::Free) {
            XrefRow::Free => {
                push_be(&mut output, 0, widths[0]);
                push_be(&mut output, 0, widths[1]);
                push_be(&mut output, 0, widths[2]);
            }
            XrefRow::Direct { offset, generation } => {
                push_be(&mut output, 1, widths[0]);
                push_be(&mut output, *offset as u64, widths[1]);
                push_be(&mut output, u64::from(*generation), widths[2]);
            }
            XrefRow::InObjStm {
                stream_objnum,
                index,
            } => {
                push_be(&mut output, 2, widths[0]);
                push_be(&mut output, u64::from(*stream_objnum), widths[1]);
                push_be(&mut output, u64::from(*index), widths[2]);
            }
        }
    }
    output
}

fn push_be(output: &mut Vec<u8>, value: u64, width: u8) {
    let width = width as usize;
    for i in (0..width).rev() {
        output.push(((value >> (i * 8)) & 0xff) as u8);
    }
}

pub fn serialize_value(value: &PdfValue) -> String {
    text_of(|output| write_value(output, value))
}

fn text_of(write: impl FnOnce(&mut Output<'_>)) -> String {
    let mut bytes = Vec::new();
    write(&mut Output {
        bytes: &mut bytes,
        drain: None,
    });
    String::from_utf8(bytes).expect("everything else is escaped")
}

/// Writes a value behind what `output` holds.
pub fn append_value(output: &mut Vec<u8>, value: &PdfValue) {
    write_value(
        &mut Output {
            bytes: output,
            drain: None,
        },
        value,
    );
}

fn append_dictionary(output: &mut Vec<u8>, dictionary: &PdfDictionary) {
    write_dictionary(
        &mut Output {
            bytes: output,
            drain: None,
        },
        dictionary,
    );
}

fn write_value(output: &mut Output<'_>, value: &PdfValue) {
    match value {
        PdfValue::Null => output.bytes.extend_from_slice(b"null"),
        PdfValue::Bool(true) => output.bytes.extend_from_slice(b"true"),
        PdfValue::Bool(false) => output.bytes.extend_from_slice(b"false"),
        // Writing to a list of bytes cannot fail.
        PdfValue::Integer(value) => _ = write!(output.bytes, "{value}"),
        PdfValue::Number(value) => {
            output
                .bytes
                .extend_from_slice(serialize_number(*value).as_bytes());
        }
        PdfValue::Name(name) => write_name(output, name),
        PdfValue::String(string) => write_string(output, string),
        PdfValue::Array(values) => {
            output.bytes.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.bytes.push(b' ');
                }
                write_value(output, value);
            }
            output.bytes.push(b']');
        }
        PdfValue::Dictionary(dictionary) => write_dictionary(output, dictionary),
        PdfValue::Reference(ObjectRef {
            object_number,
            generation,
        }) => _ = write!(output.bytes, "{object_number} {generation} R"),
    }
    output.make_room();
}

/// Six decimals, and below 0.1 one more for each zero after the point, so
/// that a small number keeps six significant digits too. A scale of 1/2048
/// cut to 0.000488 moves the far side of a page by a third of a point.
/// Nothing on a page is as small as 1e-15, so the digits end there; PDF has
/// no exponent notation (ISO 32000-1 §7.3.3).
///
/// Nor does it have an infinity or a "not a number". The parsers refuse both,
/// so only arithmetic can make one, and it is written as `null`: the file
/// stays a PDF file, and the entry counts as missing (§7.3.7) instead of
/// taking a value nobody chose.
fn serialize_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value.fract() == 0.0 {
        return format!("{value:.0}");
    }
    let zeros = (-value.abs().log10()).ceil() - 1.0;
    let decimals = 6 + zeros.clamp(0.0, 9.0) as usize;
    let mut number = format!("{value:.decimals$}");
    while number.contains('.') && number.ends_with('0') {
        number.pop();
    }
    if number.ends_with('.') {
        number.pop();
    }
    number
}

/// First code point of the block (in Supplementary Private Use Area B) that
/// stands for name bytes which are not valid UTF-8: byte `b` is held as
/// `RAW_NAME_BYTE + b`.
const RAW_NAME_BYTE: u32 = 0x10_FE00;

/// The text of a name, given its bytes with every `#xx` already resolved.
///
/// A name is a sequence of bytes (ISO 32000-1 §7.3.5), UTF-8 only by
/// convention: font names in a legacy CJK or Latin-1 encoding are common.
/// Bytes that are not UTF-8 are held as private code points, so two names
/// that differ stay different and [`serialize_value`] writes back the bytes
/// that were read. Every parser that builds a [`PdfValue::Name`] or a
/// dictionary key has to use this function: a resource is found by comparing
/// the name in a content stream with the key in a dictionary.
pub fn decode_name(raw: &[u8]) -> String {
    let mut name = String::with_capacity(raw.len());
    for chunk in raw.utf8_chunks() {
        for character in chunk.valid().chars() {
            if raw_name_byte(character).is_some() {
                // The file really holds a code point of the block. Taken byte
                // by byte it cannot be mistaken for a stand-in.
                let mut buffer = [0; 4];
                push_raw_name_bytes(&mut name, character.encode_utf8(&mut buffer).as_bytes());
            } else {
                name.push(character);
            }
        }
        push_raw_name_bytes(&mut name, chunk.invalid());
    }
    name
}

fn push_raw_name_bytes(name: &mut String, bytes: &[u8]) {
    name.extend(
        bytes
            .iter()
            .filter_map(|byte| char::from_u32(RAW_NAME_BYTE + u32::from(*byte))),
    );
}

/// The byte a code point of the [`RAW_NAME_BYTE`] block stands for.
fn raw_name_byte(character: char) -> Option<u8> {
    u32::from(character)
        .checked_sub(RAW_NAME_BYTE)
        .and_then(|byte| u8::try_from(byte).ok())
}

fn write_name(output: &mut Output<'_>, name: &str) {
    output.bytes.push(b'/');
    let mut buffer = [0; 4];
    for character in name.chars() {
        match raw_name_byte(character) {
            Some(byte) => push_name_byte(output.bytes, byte),
            None => {
                for byte in character.encode_utf8(&mut buffer).bytes() {
                    push_name_byte(output.bytes, byte);
                }
            }
        }
    }
}

/// Writes one byte of a name: itself when it is a regular character in
/// `!`..`~` other than `#`, and `#xx` otherwise (ISO 32000-1 §7.3.5).
fn push_name_byte(encoded: &mut Vec<u8>, byte: u8) {
    if byte == b'#' || !(b'!'..=b'~').contains(&byte) || is_delimiter(byte) {
        const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
        let digits = [byte >> 4, byte & 15].map(|digit| DIGITS[usize::from(digit)]);
        encoded.extend_from_slice(&[b'#', digits[0], digits[1]]);
    } else {
        encoded.push(byte);
    }
}

pub fn serialize_dictionary(dictionary: &PdfDictionary) -> String {
    text_of(|output| write_dictionary(output, dictionary))
}

fn write_dictionary(output: &mut Output<'_>, dictionary: &PdfDictionary) {
    output.bytes.extend_from_slice(b"<<");
    for (key, value) in dictionary {
        write_name(output, key);
        output.bytes.push(b' ');
        write_value(output, value);
        output.bytes.push(b' ');
    }
    output.bytes.extend_from_slice(b">>");
}

pub fn serialize_string(string: &PdfString) -> String {
    text_of(|output| write_string(output, string))
}

/// How each byte is written in a literal string, and how many bytes that is.
static ESCAPES: [([u8; 4], u8); 256] = {
    let mut escapes = [([0; 4], 4); 256];
    let mut byte = 0;
    while byte < 256 {
        let value = byte as u8;
        let short = match value {
            b'(' | b')' | b'\\' => value,
            b'\n' => b'n',
            b'\r' => b'r',
            b'\t' => b't',
            0x08 => b'b',
            0x0C => b'f',
            _ => 0,
        };
        escapes[byte] = if short != 0 {
            ([b'\\', short, 0, 0], 2)
        } else if value >= b' ' && value <= b'~' {
            ([value, 0, 0, 0], 1)
        } else {
            let digits = [value >> 6, (value >> 3) & 7, value & 7];
            (
                [b'\\', b'0' + digits[0], b'0' + digits[1], b'0' + digits[2]],
                4,
            )
        };
        byte += 1;
    }
    escapes
};

fn write_string(output: &mut Output<'_>, PdfString(bytes): &PdfString) {
    output.bytes.push(b'(');
    for part in bytes.chunks(1 << 12) {
        for byte in part {
            let (escaped, length) = &ESCAPES[usize::from(*byte)];
            output
                .bytes
                .extend_from_slice(&escaped[..usize::from(*length)]);
        }
        output.make_room();
    }
    output.bytes.push(b')');
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::types::PdfStream;
    use proptest::prelude::*;

    #[test]
    fn xref_entry_widths_picks_minimal_field_widths() {
        // Small offsets and small member counts → 1/1/1.
        assert_eq!(xref_entry_widths(0, 0), [1, 1, 1]);
        assert_eq!(xref_entry_widths(255, 250), [1, 1, 1]);
        // Offsets crossing 8-bit boundary need 2 bytes.
        assert_eq!(xref_entry_widths(256, 0), [1, 2, 1]);
        // Offsets crossing 16-bit boundary need 3 bytes (typical small docs).
        assert_eq!(xref_entry_widths(65_535, 65_535), [1, 2, 2]);
        assert_eq!(xref_entry_widths(65_536, 65_536), [1, 3, 3]);
        // Offsets in 24-bit range need 3 bytes.
        assert_eq!(xref_entry_widths(16_777_215, 0), [1, 3, 1]);
        assert_eq!(xref_entry_widths(16_777_216, 0), [1, 4, 1]);
    }

    #[test]
    fn a_container_is_packed_the_same_however_long_its_values_are() {
        let long = PdfValue::String(PdfString((0..=255).cycle().take(300_000).collect()));
        let values = [PdfValue::Integer(42), long, PdfValue::Bool(true)];
        let chunk: Vec<(ObjectRef, &PdfValue)> = (7..)
            .map(|number| ObjectRef::new(number, 0))
            .zip(&values)
            .collect();
        let pack = pack_objstm_chunk(&chunk);
        let texts: Vec<String> = values.iter().map(serialize_value).collect();
        let last = 4 + texts[1].len();
        let header = format!("7 0 8 3 9 {last} ");
        let whole = format!("{header}{} ", texts.join(" "));
        assert_eq!((pack.first, pack.members), (header.len(), 3));
        assert!(pack.body == flate_encode(whole.as_bytes()).unwrap());
    }

    #[test]
    fn no_value_is_longer_than_it_is_said_to_be() {
        let name = PdfValue::Name(decode_name(b"a#\xFF \xC3\xBC"));
        let all = PdfValue::String(PdfString((0..=255).collect()));
        let numbers = [f64::MAX, f64::MIN, -1.0e-12, 0.1 + 0.2, -123456.789].map(PdfValue::Number);
        let entries = PdfDictionary::from([("K\u{e9}".to_string(), all.clone())]);
        let mut values = vec![PdfValue::Null, PdfValue::Integer(i64::MIN), name, all];
        values.extend(numbers);
        values.push(PdfValue::Dictionary(entries));
        values.push(PdfValue::Reference(ObjectRef::new(8_388_607, 65_535)));
        values.push(PdfValue::Array(values.clone()));
        for value in &values {
            let text = serialize_value(value);
            assert!(text.len() <= written_length(value)[0], "{text}");
        }
    }

    fn name_text(name: &str) -> String {
        text_of(|output| write_name(output, name))
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() {
            return true;
        }
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// The one assertion in this module that discriminates a direct
    /// emission from an ObjStm member. A direct object is written by
    /// `write_indirect_object` as a whole `"\nN 0 obj\n"` line; a packed
    /// member appears in the ObjStm body only as the header pair
    /// `"N offset "` plus its serialized value, so the `obj` keyword is
    /// never present for it.
    ///
    /// Searching the output plaintext for a dictionary's *keys* is not a
    /// substitute in either direction. `flate2` resolves to the pure-Rust
    /// `miniz_oxide` backend here, whose raw-block fallback emits a
    /// **stored** (uncompressed) deflate block for small inputs, so a
    /// packed ObjStm body of a few dozen bytes lands in the output
    /// verbatim. Key presence therefore does not prove "direct" and key
    /// absence does not prove "packed". This is a property of that
    /// backend, not of DEFLATE in general.
    ///
    /// Assumes generation 0, and would also match a freshly-allocated
    /// ObjStm container or the xref-stream object if a tested object
    /// number collided with one. Container numbers start at
    /// `max_object_number + 1`, so every number a test asserts on must
    /// stay at or below the file's `max_object_number`.
    fn emitted_directly(output: &[u8], number: u32) -> bool {
        contains_bytes(output, format!("\n{number} 0 obj\n").as_bytes())
    }

    fn signature_dictionary() -> PdfValue {
        let mut dict = PdfDictionary::new();
        dict.insert("Type".to_string(), PdfValue::Name("Sig".to_string()));
        dict.insert(
            "Filter".to_string(),
            PdfValue::Name("Adobe.PPKLite".to_string()),
        );
        dict.insert(
            "SubFilter".to_string(),
            PdfValue::Name("adbe.pkcs7.detached".to_string()),
        );
        dict.insert(
            "ByteRange".to_string(),
            PdfValue::Array(vec![
                PdfValue::Integer(0),
                PdfValue::Integer(1234),
                PdfValue::Integer(5678),
                PdfValue::Integer(910),
            ]),
        );
        PdfValue::Dictionary(dict)
    }

    fn control_dictionary() -> PdfValue {
        let mut dict = PdfDictionary::new();
        dict.insert("Type".to_string(), PdfValue::Name("ExtGState".to_string()));
        dict.insert("ControlMarker".to_string(), PdfValue::Bool(true));
        PdfValue::Dictionary(dict)
    }

    fn xref_stream_file(objects: BTreeMap<ObjectRef, PdfObject>) -> PdfFile {
        let max_object_number = objects
            .keys()
            .map(|object_ref| object_ref.object_number)
            .max()
            .unwrap_or(0);
        PdfFile {
            version: "1.7".to_string(),
            objects: objects.into(),
            trailer: PdfDictionary::new(),
            max_object_number,
            xref_form: XrefForm::Stream,
        }
    }

    #[test]
    fn signature_dictionary_stays_direct_in_xref_stream_output() {
        let mut objects = BTreeMap::new();
        objects.insert(
            ObjectRef::new(5, 0),
            PdfObject::Value(signature_dictionary()),
        );
        objects.insert(ObjectRef::new(6, 0), PdfObject::Value(control_dictionary()));
        let output = serialize_pdf(&xref_stream_file(objects));

        assert!(
            emitted_directly(&output, 5),
            "signature dictionary must be emitted as its own indirect object"
        );
        assert!(
            !emitted_directly(&output, 6),
            "a dictionary without signature keys must still be packed into the ObjStm"
        );
        assert!(
            contains_bytes(&output, b"/ObjStm"),
            "the control object should still produce an object stream container"
        );
        // Smoke check only, NOT the discriminating assertion: see
        // `emitted_directly`. A packed sig dict's bytes could reach the
        // output verbatim too, so this would pass in the broken world.
        // It records the brief's stated requirement that /ByteRange be
        // readable in the saved plaintext.
        assert!(
            contains_bytes(&output, b"/ByteRange"),
            "/ByteRange should be readable in the saved plaintext"
        );
    }

    #[test]
    fn doc_time_stamp_and_bare_byte_range_dictionaries_stay_direct() {
        let mut time_stamp = PdfDictionary::new();
        time_stamp.insert(
            "Type".to_string(),
            PdfValue::Name("DocTimeStamp".to_string()),
        );
        let mut bare_byte_range = PdfDictionary::new();
        bare_byte_range.insert(
            "ByteRange".to_string(),
            PdfValue::Array(vec![PdfValue::Integer(0), PdfValue::Integer(0)]),
        );

        let mut objects = BTreeMap::new();
        objects.insert(
            ObjectRef::new(3, 0),
            PdfObject::Value(PdfValue::Dictionary(time_stamp)),
        );
        objects.insert(
            ObjectRef::new(4, 0),
            PdfObject::Value(PdfValue::Dictionary(bare_byte_range)),
        );
        objects.insert(ObjectRef::new(5, 0), PdfObject::Value(control_dictionary()));
        let output = serialize_pdf(&xref_stream_file(objects));

        assert!(
            emitted_directly(&output, 3),
            "a /Type /DocTimeStamp dictionary must be emitted directly"
        );
        assert!(
            emitted_directly(&output, 4),
            "a bare /ByteRange dictionary must be emitted directly"
        );
        assert!(
            !emitted_directly(&output, 5),
            "the control dictionary must still be packed"
        );
        // Smoke checks only, NOT the discriminating assertions: see
        // `emitted_directly`.
        assert!(contains_bytes(&output, b"/DocTimeStamp"));
        assert!(contains_bytes(&output, b"/ByteRange"));
    }

    #[test]
    fn inline_nested_signature_dictionary_keeps_its_container_direct() {
        // An AcroForm field whose /V is a direct signature dictionary
        // rather than a reference. Packing the field would bury the
        // /ByteRange inside the ObjStm exactly as if the signature had
        // been packed itself.
        let mut field = PdfDictionary::new();
        field.insert("FT".to_string(), PdfValue::Name("Sig".to_string()));
        field.insert(
            "T".to_string(),
            PdfValue::String(PdfString(b"Sig1".to_vec())),
        );
        field.insert("V".to_string(), signature_dictionary());

        // And one level deeper, reached through an array, to prove the
        // walk covers both container kinds.
        let mut kids_holder = PdfDictionary::new();
        kids_holder.insert(
            "Kids".to_string(),
            PdfValue::Array(vec![PdfValue::Dictionary(BTreeMap::from([(
                "V".to_string(),
                signature_dictionary(),
            )]))]),
        );

        let mut objects = BTreeMap::new();
        objects.insert(
            ObjectRef::new(4, 0),
            PdfObject::Value(PdfValue::Dictionary(field)),
        );
        objects.insert(
            ObjectRef::new(5, 0),
            PdfObject::Value(PdfValue::Dictionary(kids_holder)),
        );
        objects.insert(ObjectRef::new(6, 0), PdfObject::Value(control_dictionary()));
        let output = serialize_pdf(&xref_stream_file(objects));

        assert!(
            emitted_directly(&output, 4),
            "a field carrying an inline signature dictionary must stay direct"
        );
        assert!(
            emitted_directly(&output, 5),
            "an inline signature dictionary nested through an array must keep its container direct"
        );
        assert!(
            !emitted_directly(&output, 6),
            "the control dictionary must still be packed"
        );
    }

    #[test]
    fn must_stay_direct_only_matches_signature_shaped_dictionaries() {
        assert!(must_stay_direct(&signature_dictionary()));
        assert!(!must_stay_direct(&control_dictionary()));
        assert!(!must_stay_direct(&PdfValue::Integer(42)));
        assert!(!must_stay_direct(&PdfValue::Array(vec![PdfValue::Name(
            "Sig".to_string()
        )])));

        let mut annotation = PdfDictionary::new();
        annotation.insert("Type".to_string(), PdfValue::Name("Annot".to_string()));
        annotation.insert("FT".to_string(), PdfValue::Name("Sig".to_string()));
        assert!(
            !must_stay_direct(&PdfValue::Dictionary(annotation)),
            "a signature widget carries no ByteRange and may still be packed"
        );

        // A reference to a signature dictionary is a leaf: the referenced
        // object is caught on its own pass, so the referrer may pack.
        let mut referring = PdfDictionary::new();
        referring.insert("V".to_string(), PdfValue::Reference(ObjectRef::new(9, 0)));
        assert!(
            !must_stay_direct(&PdfValue::Dictionary(referring)),
            "an indirect reference must not drag its referrer out of the ObjStm"
        );
    }

    #[test]
    fn must_stay_direct_finds_signature_dictionaries_nested_inline() {
        let mut field = PdfDictionary::new();
        field.insert("FT".to_string(), PdfValue::Name("Sig".to_string()));
        field.insert("V".to_string(), signature_dictionary());
        assert!(must_stay_direct(&PdfValue::Dictionary(field)));

        assert!(must_stay_direct(&PdfValue::Array(vec![
            PdfValue::Integer(1),
            signature_dictionary(),
        ])));

        // Nested well inside the depth budget.
        let mut nested = signature_dictionary();
        for _ in 0..10 {
            nested = PdfValue::Dictionary(BTreeMap::from([("Wrap".to_string(), nested)]));
        }
        assert!(must_stay_direct(&nested));

        // A deep chain with no signature anywhere still packs, as long as
        // it stays inside the budget.
        let mut plain = PdfValue::Integer(0);
        for _ in 0..10 {
            plain = PdfValue::Dictionary(BTreeMap::from([("Wrap".to_string(), plain)]));
        }
        assert!(!must_stay_direct(&plain));
    }

    #[test]
    fn must_stay_direct_fails_toward_direct_when_the_depth_budget_runs_out() {
        let mut too_deep = PdfValue::Integer(0);
        for _ in 0..(MUST_STAY_DIRECT_MAX_DEPTH + 1) {
            too_deep = PdfValue::Dictionary(BTreeMap::from([("Wrap".to_string(), too_deep)]));
        }
        assert!(
            must_stay_direct(&too_deep),
            "exhausting the depth budget must answer 'keep it direct', the always-legal side"
        );
    }

    #[test]
    fn build_xref_stream_data_serialises_widths_big_endian() {
        let direct = XrefRow::Direct {
            offset: 0x1234,
            generation: 0,
        };
        let packed = XrefRow::InObjStm {
            stream_objnum: 5,
            index: 3,
        };
        let rows = BTreeMap::from([(1, direct), (2, packed)]);
        let widths = [1u8, 2u8, 1u8];
        let data = build_xref_stream_data(&rows, &[(0, 3)], widths);
        // Each row is 1+2+1 = 4 bytes.
        assert_eq!(data.len(), 12);
        // Free row.
        assert_eq!(&data[0..4], &[0, 0, 0, 0]);
        // Direct row: type=1, offset=0x1234 BE → 0x12 0x34, gen=0.
        assert_eq!(&data[4..8], &[1, 0x12, 0x34, 0]);
        // InObjStm row: type=2, stream_objnum=5, index=3.
        assert_eq!(&data[8..12], &[2, 0, 5, 3]);
    }

    #[test]
    fn small_numbers_keep_six_significant_digits() {
        for (value, text) in [
            (0.00048828125, "0.000488281"),
            (-0.0000123, "-0.0000123"),
            (0.012345678, "0.0123457"),
            // From 0.1 on, six decimals as before.
            (0.123456789, "0.123457"),
            (0.1, "0.1"),
            (0.05, "0.05"),
            (12.3000000001, "12.3"),
            (-3.5, "-3.5"),
            (600.0, "600"),
            (1e-20, "0"),
        ] {
            assert_eq!(serialize_number(value), text);
        }
    }

    #[test]
    fn a_number_that_is_not_finite_is_written_as_null() {
        for value in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert_eq!(serialize_value(&PdfValue::Number(value)), "null");
        }
    }

    #[test]
    fn subsections_cover_the_rows_there_are_once_the_gaps_are_large() {
        let rows = |numbers: &[u32]| -> BTreeMap<u32, XrefRow> {
            numbers
                .iter()
                .map(|number| (*number, XrefRow::Free))
                .collect()
        };
        // 100,000 free rows, and one more.
        assert_eq!(
            xref_subsections(&rows(&[0, 1, 100_002]), 100_003),
            [(0, 100_003)]
        );
        assert_eq!(
            xref_subsections(&rows(&[0, 1, 5, 6, 7, 100_005]), 100_007),
            [(0, 2), (5, 3), (100_005, 1)]
        );
        assert_eq!(
            xref_subsections(&rows(&[0, u32::MAX - 1]), u32::MAX),
            [(0, 1), (u32::MAX - 1, 1)]
        );
    }

    #[test]
    fn name_bytes_that_are_not_utf8_keep_their_value() {
        // Latin-1 "caf\xe9" and "caf\xe8" used to become one name.
        assert_ne!(decode_name(b"caf\xe9"), decode_name(b"caf\xe8"));
        assert_eq!(name_text(&decode_name(b"caf\xe9")), "/caf#E9");
        // UTF-8 stays readable in memory.
        assert_eq!(decode_name(b"caf\xc3\xa9"), "caf\u{e9}");
        assert_eq!(name_text("caf\u{e9}"), "/caf#C3#A9");
        // A code point of the stand-in block that the file itself holds.
        let own = "\u{10FEE9}";
        assert_ne!(decode_name(own.as_bytes()), decode_name(b"\xe9"));
        assert_eq!(name_text(&decode_name(own.as_bytes())), "/#F4#8F#BB#A9");
    }

    proptest! {
        #[test]
        fn a_number_reads_back_almost_unchanged(
            digits in -999_999_999i64..999_999_999,
            exponent in 0..15i32,
        ) {
            let value = digits as f64 / 10f64.powi(exponent);
            prop_assume!(value.abs() > 1e-9);
            let text = serialize_number(value);
            prop_assert!(!text.contains(['e', 'E']));
            let read: f64 = text.parse().unwrap();
            prop_assert!((read - value).abs() <= value.abs() * 5.1e-6, "{} as {}", value, text);
        }

        #[test]
        fn any_name_is_written_with_the_bytes_it_was_read_from(
            raw in proptest::collection::vec(any::<u8>(), 0..24)
        ) {
            let mut expected = vec![b'/'];
            raw.iter().for_each(|byte| push_name_byte(&mut expected, *byte));
            prop_assert_eq!(name_text(&decode_name(&raw)).into_bytes(), expected);
        }
    }

    /// One document over the shapes the writer treats differently: object
    /// numbers with gaps, generations, streams, both cross-reference forms.
    fn any_file() -> impl Strategy<Value = PdfFile> {
        // The high numbers leave more free ones than one subsection may hold.
        let object_number =
            prop_oneof![30 => 3..40u32, 1 => 60_000..70_000u32, 1 => 8_000_000..8_300_000u32];
        let generation = prop_oneof![4 => Just(0u16), 1 => any::<u16>()];
        let stream = (
            proptest::collection::vec(any::<u8>(), 0..200),
            // Data that looks like the end of its own stream.
            proptest::sample::select(vec!["", "\nendstream\nendobj\n", "\r"]),
        )
            .prop_map(|(mut data, tail)| {
                data.extend_from_slice(tail.as_bytes());
                PdfObject::Stream(PdfStream {
                    dict: BTreeMap::from([(
                        "Length".to_string(),
                        PdfValue::Integer(data.len() as i64),
                    )]),
                    data: data.into(),
                })
            });
        let object = prop_oneof![3 => any_value().prop_map(PdfObject::Value), 1 => stream];
        (
            proptest::collection::btree_map(object_number, (generation, object), 0..12),
            any::<bool>(),
        )
            .prop_map(|(objects, classic)| {
                let mut file = xref_stream_file(BTreeMap::new());
                if classic {
                    file.xref_form = XrefForm::Classic;
                }
                let name = |name: &str| PdfValue::Name(name.to_string());
                file.trailer.insert(
                    "Root".to_string(),
                    PdfValue::Reference(ObjectRef::new(1, 0)),
                );
                let catalog = BTreeMap::from([
                    ("Type".to_string(), name("Catalog")),
                    (
                        "Pages".to_string(),
                        PdfValue::Reference(ObjectRef::new(2, 0)),
                    ),
                ]);
                let pages = BTreeMap::from([
                    ("Type".to_string(), name("Pages")),
                    ("Count".to_string(), PdfValue::Integer(0)),
                    ("Kids".to_string(), PdfValue::Array(Vec::new())),
                ]);
                for (number, dictionary) in [(1, catalog), (2, pages)] {
                    file.insert_object(
                        ObjectRef::new(number, 0),
                        PdfObject::Value(PdfValue::Dictionary(dictionary)),
                    );
                }
                for (number, (generation, object)) in objects {
                    file.insert_object(ObjectRef::new(number, generation), object);
                }
                file
            })
    }

    fn any_value() -> impl Strategy<Value = PdfValue> {
        let bytes = || proptest::collection::vec(any::<u8>(), 0..12);
        let leaf = prop_oneof![
            Just(PdfValue::Null),
            any::<bool>().prop_map(PdfValue::Bool),
            any::<i64>().prop_map(PdfValue::Integer),
            // Halves are exact in decimal; whole numbers read back as integers.
            any::<i32>().prop_map(|n| PdfValue::Number(f64::from(n) + 0.5)),
            bytes().prop_map(|raw| PdfValue::Name(decode_name(&raw))),
            bytes().prop_map(|raw| PdfValue::String(PdfString(raw))),
            (any::<u32>(), any::<u16>())
                .prop_map(|(n, g)| PdfValue::Reference(ObjectRef::new(n, g))),
        ];
        leaf.prop_recursive(3, 24, 6, move |inner| {
            prop_oneof![
                proptest::collection::vec(inner.clone(), 0..6).prop_map(PdfValue::Array),
                proptest::collection::btree_map(
                    bytes().prop_map(|raw| decode_name(&raw)),
                    inner,
                    0..6
                )
                .prop_map(PdfValue::Dictionary),
            ]
        })
    }

    /// What a later revision does to one object.
    #[derive(Debug, Clone)]
    enum Change {
        Free,
        /// With the generation it is written under: any, because files with a
        /// lower one than before exist.
        Replace(u16, PdfValue),
    }

    fn any_change() -> impl Strategy<Value = Change> {
        prop_oneof![
            Just(Change::Free),
            (prop_oneof![Just(0u16), Just(1), any::<u16>()], any_value())
                .prop_map(|(generation, value)| Change::Replace(generation, value)),
        ]
    }

    /// Appends a revision with a classic section to a saved file.
    fn append_changes(saved: &mut Vec<u8>, changes: &BTreeMap<u32, Change>) {
        let text = String::from_utf8_lossy(saved);
        let previous = text[text.rfind("startxref").unwrap() + 9..]
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        let mut rows = String::new();
        for (number, change) in changes {
            match change {
                Change::Free => write!(rows, "{number} 1\n0000000000 00001 f \n").unwrap(),
                Change::Replace(generation, value) => {
                    let offset = saved.len();
                    write!(rows, "{number} 1\n{offset:010} {generation:05} n \n").unwrap();
                    let body = serialize_value(value);
                    saved.extend_from_slice(
                        format!("{number} {generation} obj\n{body}\nendobj\n").as_bytes(),
                    );
                }
            }
        }
        let start = saved.len();
        saved.extend_from_slice(
            format!(
                "xref\n{rows}trailer\n<< /Size 1 /Root 1 0 R /Prev {previous} >>\nstartxref\n{start}\n%%EOF\n"
            )
            .as_bytes(),
        );
    }

    proptest! {
        #[test]
        fn only_the_newest_revision_of_an_object_is_saved_again(
            file in any_file(),
            changes in proptest::collection::btree_map(3..40u32, any_change(), 1..12),
        ) {
            // Above the document's numbers are the writer's own object streams.
            let limit = file.max_object_number;
            let mut changes = changes;
            changes.retain(|number, _| *number <= limit);
            let mut original = serialize_pdf(&file);
            append_changes(&mut original, &changes);

            let mut expected = file.objects.clone();
            expected.retain(|object_ref, _| !changes.contains_key(&object_ref.object_number));
            for (number, change) in &changes {
                if let Change::Replace(generation, value) = change {
                    expected.insert(
                        ObjectRef::new(*number, *generation),
                        PdfObject::Value(value.clone()),
                    );
                }
            }
            // The random references may point at a freed number, which the
            // parser turns into null; compare which objects there are, and
            // the content where nothing was freed.
            let read = crate::parser::parse_pdf(&original)
                .map_err(|error| TestCaseError::fail(error.to_string()))?
                .file;
            let mut objects = read.objects.clone();
            objects.retain(|object_ref, _| object_ref.object_number <= limit);
            prop_assert!(objects.keys().eq(expected.keys()));
            if !changes.values().any(|change| matches!(change, Change::Free)) {
                prop_assert_eq!(&objects, &expected);
            }

            let mut again = crate::parser::parse_pdf(&serialize_pdf(&read))
                .map_err(|error| TestCaseError::fail(error.to_string()))?
                .file
                .objects;
            again.retain(|object_ref, _| object_ref.object_number <= read.max_object_number);
            prop_assert_eq!(again, read.objects);
        }

        #[test]
        fn a_saved_file_reads_back_as_the_same_objects(file in any_file()) {
            let saved = serialize_pdf(&file);
            let read = crate::parser::parse_pdf(&saved)
                .map_err(|error| TestCaseError::fail(error.to_string()))?
                .file;
            let mut objects = read.objects;
            // The cross-reference stream is an object of its own.
            objects.retain(|object_ref, _| object_ref.object_number <= file.max_object_number);
            prop_assert_eq!(&objects, &file.objects);
        }
    }
}
