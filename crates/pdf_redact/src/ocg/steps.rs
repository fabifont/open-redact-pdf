//! A content stream as far as layers and what it draws are concerned, read
//! once however often it is drawn.

use std::collections::BTreeMap;
use std::rc::Rc;

use pdf_content::{Operation, PaintOperator, parse_content_stream};
use pdf_objects::limits::{Limit, charge};
use pdf_objects::{
    ObjectRef, PdfDictionary, PdfError, PdfFile, PdfObject, PdfResult, PdfValue, decode_stream,
    document::get_stream,
};

/// How many bytes all streams may decode to. A document may have more when it
/// is large itself: content is seldom compressed to less than a tenth.
const MAX_BYTES: usize = 1 << 26;
const MAX_BYTES_PER_BYTE: usize = 64;

/// How many streams are looked at, each once for every set of names it is
/// drawn with, and how many steps that may take after the first time.
const MAX_VISITS: usize = 1 << 14;
const MAX_REPEATED_STEPS: usize = 1 << 22;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// `BDC` with the tag `/OC` and the name of a property list.
    Layer(String),
    /// Any other `BDC`, and `BMC`.
    Mark,
    /// `EMC`.
    End,
    Save,
    Restore,
    /// `Do`.
    Draw(String),
    /// `gs`.
    State(String),
    /// `Tf`.
    Font(String),
    /// `Tr`.
    Mode(i64),
    /// `cs` and `CS`.
    Space {
        strokes: bool,
    },
    /// `sc`, `scn` and their like, with the name of a pattern.
    Color {
        strokes: bool,
        pattern: Option<String>,
    },
    /// `g`, `rg`, `k`: a colour with its space.
    Device {
        strokes: bool,
    },
    /// A path is painted.
    Paint {
        fills: bool,
        strokes: bool,
    },
    Text,
    /// An inline image.
    Image,
    /// `sh`.
    Shade,
}

impl Step {
    fn of(operation: &Operation) -> Option<Self> {
        let name = || {
            let name = operation.operands.last().and_then(PdfValue::as_name);
            name.map(str::to_string)
        };
        let operator = operation.operator.as_str();
        Some(match operator {
            "BDC" => match &operation.operands[..] {
                [PdfValue::Name(tag), PdfValue::Name(name)] if tag == "OC" => {
                    Self::Layer(name.clone())
                }
                _ => Self::Mark,
            },
            "BMC" => Self::Mark,
            "EMC" => Self::End,
            "q" => Self::Save,
            "Q" => Self::Restore,
            "Do" => Self::Draw(name()?),
            "gs" => Self::State(name()?),
            "Tf" => Self::Font(operation.operands.first()?.as_name()?.to_string()),
            "Tr" => Self::Mode(operation.operands.first()?.as_integer()?),
            "cs" | "CS" => Self::Space {
                strokes: operator == "CS",
            },
            "sc" | "SC" | "scn" | "SCN" => Self::Color {
                strokes: operator.starts_with('S'),
                pattern: name(),
            },
            "g" | "rg" | "k" => Self::Device { strokes: false },
            "G" | "RG" | "K" => Self::Device { strokes: true },
            "Tj" | "TJ" | "'" | "\"" => Self::Text,
            "BI" => Self::Image,
            "sh" => Self::Shade,
            "n" => return None,
            _ => {
                PaintOperator::from_operator(operator)?;
                let is_both = matches!(operator, "B" | "B*" | "b" | "b*");
                let strokes = is_both || matches!(operator, "S" | "s");
                Self::Paint {
                    fills: is_both || !strokes,
                    strokes,
                }
            }
        })
    }

    pub(crate) fn has_name(&self) -> bool {
        matches!(
            self,
            Self::Layer(_)
                | Self::Draw(_)
                | Self::State(_)
                | Self::Font(_)
                | Self::Color {
                    pattern: Some(_),
                    ..
                }
        )
    }
}

#[derive(Debug, Default)]
pub(crate) struct Steps {
    /// Each with the index of its operation.
    pub(crate) steps: Vec<(usize, Step)>,
    /// How many operations there are.
    pub(crate) count: usize,
    /// Whether it depends on the resources around it at all.
    pub(crate) has_names: bool,
}

impl Steps {
    pub(crate) fn of(operations: &[Operation]) -> Self {
        let mut steps: Vec<(usize, Step)> = Vec::new();
        for (index, operation) in operations.iter().enumerate() {
            let Some(step) = Step::of(operation) else {
                continue;
            };
            match (steps.last(), &step) {
                // Nothing happens in between.
                (Some((_, Step::Save)), Step::Restore) => {
                    steps.pop();
                }
                (Some((_, last)), Step::Text | Step::Paint { .. }) if *last == step => {}
                _ => steps.push((index, step)),
            }
        }
        steps.shrink_to_fit();
        Self {
            has_names: steps.iter().any(|(_, step)| step.has_name()),
            count: operations.len(),
            steps,
        }
    }
}

/// Reads the streams of a document, within bounds for all of them together.
pub(crate) struct Reader<'a> {
    file: &'a PdfFile,
    read: BTreeMap<ObjectRef, PdfResult<Rc<Steps>>>,
    bytes_left: usize,
    visits: usize,
    repeated: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(file: &'a PdfFile) -> Self {
        let sizes = file.objects.values().map(|object| match object {
            PdfObject::Stream(stream) => stream.data.len(),
            PdfObject::Value(_) => 0,
        });
        let bytes_left = MAX_BYTES.saturating_add(sizes.sum::<usize>() * MAX_BYTES_PER_BYTE);
        Self {
            file,
            read: BTreeMap::new(),
            bytes_left,
            visits: 0,
            repeated: 0,
        }
    }

    /// Reads a stream that is drawn with `scopes` sets of names around it.
    /// The outer error is for all of the document, the inner one for a stream
    /// that cannot be read.
    pub(crate) fn visit(
        &mut self,
        stream_ref: ObjectRef,
        scopes: usize,
    ) -> PdfResult<PdfResult<Rc<Steps>>> {
        self.visits += 1;
        if self.visits > MAX_VISITS {
            return Err(too_much());
        }
        if let Some(known) = self.read.get(&stream_ref) {
            let steps = known.as_ref().map_or(0, |known| known.steps.len());
            let steps = steps * (scopes + 1);
            charge(Limit::Steps, steps)?;
            self.repeated += steps;
            if self.repeated > MAX_REPEATED_STEPS {
                return Err(too_much());
            }
            return Ok(known.clone());
        }
        let data = get_stream(self.file, stream_ref).and_then(decode_stream);
        let steps = match data {
            Ok(data) => {
                let left = self.bytes_left.checked_sub(data.len());
                self.bytes_left = left.ok_or_else(too_much)?;
                let steps = parse_content_stream(&data)
                    .map(|content| Rc::new(Steps::of(&content.operations)));
                if let Ok(steps) = &steps {
                    let each = size_of::<(usize, Step)>();
                    charge(Limit::Memory, steps.steps.len().saturating_mul(each))?;
                }
                steps
            }
            Err(error) => Err(error),
        };
        self.read.insert(stream_ref, steps.clone());
        Ok(steps)
    }
}

/// What a stream or a font was looked at with: numbers that say what it is,
/// and where the dictionaries are that it finds its names in, the innermost
/// first. The same names mean the same however often a dictionary is there.
pub(crate) type Visit = Vec<usize>;

pub(crate) fn visit_of(what: &[usize], scopes: &[&PdfDictionary]) -> Visit {
    let mut visit = what.to_vec();
    for resources in scopes.iter().rev() {
        let at = address(resources);
        if !visit[what.len()..].contains(&at) {
            visit.push(at);
        }
    }
    visit
}

pub(crate) fn address(dict: &PdfDictionary) -> usize {
    std::ptr::from_ref(dict).addr()
}

/// The numbers of an object.
pub(crate) fn number_of(object_ref: ObjectRef) -> [usize; 2] {
    [
        object_ref.object_number as usize,
        object_ref.generation as usize,
    ]
}

pub(super) fn too_much() -> PdfError {
    PdfError::Unsupported(
        "the Forms, masks and patterns of the document draw each other too often, or are too \
         large, to look for hidden layers in them"
            .to_string(),
    )
}

/// The images an image is made of or stands for: its masks and alternates.
pub(crate) fn image_parts(file: &PdfFile, image: ObjectRef) -> Vec<ObjectRef> {
    let Ok(stream) = get_stream(file, image) else {
        return Vec::new();
    };
    let masks = ["SMask", "Mask"].iter().filter_map(|key| {
        let mask = stream.dict.get(*key)?;
        super::membership::as_reference(mask)
    });
    let others = stream.dict.get("Alternates");
    let others = others.and_then(|others| file.resolve(others).ok()?.as_array());
    let others = others.into_iter().flatten().filter_map(|other| {
        let other = file.resolve_dict(other).ok()?.get("Image")?;
        super::membership::as_reference(other)
    });
    let parts = masks.chain(others);
    parts
        .filter(|part| get_stream(file, *part).is_ok())
        .collect()
}
