use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut, Index};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::error::{PdfError, PdfResult};
use crate::limits::{Limit, charge, dictionary_memory, keep, memory_of, page_scope};

pub type PdfDictionary = BTreeMap<String, PdfValue>;

/// A dictionary that many pages read and one may change: cloning it copies
/// nothing, and the first change through a clone gives that clone a copy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SharedDictionary(Arc<PdfDictionary>);

impl From<PdfDictionary> for SharedDictionary {
    fn from(dictionary: PdfDictionary) -> Self {
        Self(Arc::new(dictionary))
    }
}

impl Deref for SharedDictionary {
    type Target = PdfDictionary;

    fn deref(&self) -> &PdfDictionary {
        &self.0
    }
}

impl DerefMut for SharedDictionary {
    fn deref_mut(&mut self) -> &mut PdfDictionary {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ObjectRef {
    pub object_number: u32,
    pub generation: u16,
}

impl ObjectRef {
    pub const fn new(object_number: u32, generation: u16) -> Self {
        Self {
            object_number,
            generation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfString(pub Vec<u8>);

impl PdfString {
    pub fn to_lossy_string(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfValue {
    Null,
    Bool(bool),
    Integer(i64),
    Number(f64),
    Name(String),
    String(PdfString),
    Array(Vec<PdfValue>),
    Dictionary(PdfDictionary),
    Reference(ObjectRef),
}

impl PdfValue {
    pub fn as_name(&self) -> Option<&str> {
        match self {
            PdfValue::Name(value) => Some(value.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            PdfValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_integer(&self) -> Option<i64> {
        match self {
            PdfValue::Integer(value) => Some(*value),
            PdfValue::Number(value) if value.fract() == 0.0 => Some(*value as i64),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            PdfValue::Integer(value) => Some(*value as f64),
            PdfValue::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[PdfValue]> {
        match self {
            PdfValue::Array(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_dictionary(&self) -> Option<&PdfDictionary> {
        match self {
            PdfValue::Dictionary(dictionary) => Some(dictionary),
            _ => None,
        }
    }
}

/// The bytes of a stream as the file has them. A clone shares them, so a
/// copy of a document, and a copy of a stream with another dictionary, costs
/// nothing for its data.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StreamData(Arc<Vec<u8>>);

impl From<Vec<u8>> for StreamData {
    fn from(data: Vec<u8>) -> Self {
        Self(Arc::new(data))
    }
}

impl Deref for StreamData {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl PartialEq<Vec<u8>> for StreamData {
    fn eq(&self, other: &Vec<u8>) -> bool {
        *self.0 == *other
    }
}

impl std::fmt::Debug for StreamData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for StreamData {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for StreamData {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfStream {
    pub dict: PdfDictionary,
    pub data: StreamData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfObject {
    Value(PdfValue),
    Stream(PdfStream),
}

/// The objects of a file by reference.
///
/// A clone shares every object with the table it was made from, and a change
/// copies the one object it is about. An apply works on a clone of the
/// document, so the document is not in memory twice while it runs.
///
/// There is no iterator over mutable objects, because it would copy all of
/// them: [`ObjectTable::change_each`] keeps what does not change shared.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectTable(BTreeMap<ObjectRef, Arc<PdfObject>>);

impl ObjectTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains_key(&self, object_ref: &ObjectRef) -> bool {
        self.0.contains_key(object_ref)
    }

    pub fn get(&self, object_ref: &ObjectRef) -> Option<&PdfObject> {
        self.0.get(object_ref).map(Arc::as_ref)
    }

    /// `None` also when the object is shared and a copy of it would pass the
    /// limit on memory, which the call then fails with.
    pub fn get_mut(&mut self, object_ref: &ObjectRef) -> Option<&mut PdfObject> {
        let object = self.0.get_mut(object_ref)?;
        if Arc::get_mut(object).is_none() && !keep(copy_memory(object)) {
            return None;
        }
        Some(Arc::make_mut(object))
    }

    pub fn insert(&mut self, object_ref: ObjectRef, object: PdfObject) {
        self.0.insert(object_ref, Arc::new(object));
    }

    pub fn remove(&mut self, object_ref: &ObjectRef) {
        self.0.remove(object_ref);
    }

    pub fn keys(&self) -> impl Iterator<Item = &ObjectRef> {
        self.0.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &PdfObject> {
        self.0.values().map(Arc::as_ref)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ObjectRef, &PdfObject)> {
        self.into_iter()
    }

    /// Lets `change` change every object. One that it leaves equal to what it
    /// was stays shared with the clones of this table.
    pub fn change_each(&mut self, mut change: impl FnMut(ObjectRef, &mut PdfObject)) {
        for (object_ref, object) in &mut self.0 {
            if let Some(own) = Arc::get_mut(object) {
                change(*object_ref, own);
                continue;
            }
            // One object at a time, but one can be most of the document.
            let memory = copy_memory(object);
            let _scope = page_scope();
            if charge(Limit::Memory, memory).is_err() {
                return;
            }
            let mut copy = PdfObject::clone(object);
            change(*object_ref, &mut copy);
            if copy != **object {
                keep(memory);
                *object = Arc::new(copy);
            }
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&ObjectRef, &PdfObject) -> bool) {
        self.0.retain(|object_ref, object| keep(object_ref, object));
    }
}

impl<'a> IntoIterator for &'a ObjectTable {
    type Item = (&'a ObjectRef, &'a PdfObject);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::Iter<'a, ObjectRef, Arc<PdfObject>>,
        fn((&'a ObjectRef, &'a Arc<PdfObject>)) -> Self::Item,
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.0
            .iter()
            .map(|(object_ref, object)| (object_ref, object.as_ref()))
    }
}

/// The steps of following a reference to `value`: whoever does it goes over
/// what is there, and a file can name one large object any number of times.
fn following_cost(value: &PdfValue) -> usize {
    1 + match value {
        PdfValue::Array(items) => items.len() / 8,
        PdfValue::Dictionary(entries) => entries.len() / 8,
        PdfValue::String(PdfString(bytes)) => bytes.len() / 32,
        PdfValue::Name(name) => name.len() / 32,
        _ => 0,
    }
}

/// What a copy of `object` takes, which shares the data of a stream.
fn copy_memory(object: &PdfObject) -> usize {
    match object {
        PdfObject::Value(value) => memory_of(value),
        PdfObject::Stream(stream) => dictionary_memory(&stream.dict),
    }
}

impl Index<&ObjectRef> for ObjectTable {
    type Output = PdfObject;

    fn index(&self, object_ref: &ObjectRef) -> &PdfObject {
        &self.0[object_ref]
    }
}

impl FromIterator<(ObjectRef, PdfObject)> for ObjectTable {
    fn from_iter<I: IntoIterator<Item = (ObjectRef, PdfObject)>>(objects: I) -> Self {
        let shared = |(object_ref, object)| (object_ref, Arc::new(object));
        Self(objects.into_iter().map(shared).collect())
    }
}

impl From<BTreeMap<ObjectRef, PdfObject>> for ObjectTable {
    fn from(objects: BTreeMap<ObjectRef, PdfObject>) -> Self {
        objects.into_iter().collect()
    }
}

impl<const N: usize> From<[(ObjectRef, PdfObject); N]> for ObjectTable {
    fn from(objects: [(ObjectRef, PdfObject); N]) -> Self {
        objects.into_iter().collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum XrefEntry {
    Free,
    Uncompressed {
        offset: usize,
        generation: u16,
    },
    Compressed {
        stream_object_number: u32,
        index: u32,
    },
}

/// Cross-reference table form recorded at parse time. The serializer
/// mirrors this on save: classic-input PDFs round-trip as classic-xref,
/// xref-stream-shaped inputs round-trip as `Type /XRef` streams with
/// eligible objects packed into `Type /ObjStm` containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum XrefForm {
    Classic,
    Stream,
}

#[derive(Debug, Clone)]
pub struct PdfFile {
    pub version: String,
    /// At most one generation of an object number: a file has one
    /// cross-reference entry for a number, and the parser keeps the object
    /// the newest revision names.
    pub objects: ObjectTable,
    pub trailer: PdfDictionary,
    pub max_object_number: u32,
    pub xref_form: XrefForm,
}

impl PdfFile {
    pub fn get_object(&self, object_ref: ObjectRef) -> PdfResult<&PdfObject> {
        self.objects.get(&object_ref).ok_or_else(|| {
            PdfError::MissingObject(format!(
                "{} {}",
                object_ref.object_number, object_ref.generation
            ))
        })
    }

    pub fn get_object_mut(&mut self, object_ref: ObjectRef) -> PdfResult<&mut PdfObject> {
        self.objects.get_mut(&object_ref).ok_or_else(|| {
            PdfError::MissingObject(format!(
                "{} {}",
                object_ref.object_number, object_ref.generation
            ))
        })
    }

    /// Pays for what is behind the reference, so that a walk over references
    /// ends with the call when one object is named without end.
    pub fn get_value(&self, object_ref: ObjectRef) -> PdfResult<&PdfValue> {
        match self.get_object(object_ref)? {
            PdfObject::Value(value) => {
                charge(Limit::Steps, following_cost(value))?;
                Ok(value)
            }
            PdfObject::Stream(_) => Err(PdfError::Corrupt(format!(
                "expected value object at {} {}",
                object_ref.object_number, object_ref.generation
            ))),
        }
    }

    pub fn get_dictionary(&self, object_ref: ObjectRef) -> PdfResult<&PdfDictionary> {
        match self.get_value(object_ref)? {
            PdfValue::Dictionary(dictionary) => Ok(dictionary),
            _ => Err(PdfError::Corrupt(format!(
                "expected dictionary at {} {}",
                object_ref.object_number, object_ref.generation
            ))),
        }
    }

    pub fn resolve<'a>(&'a self, value: &'a PdfValue) -> PdfResult<&'a PdfValue> {
        match value {
            PdfValue::Reference(object_ref) => self.get_value(*object_ref),
            _ => Ok(value),
        }
    }

    pub fn resolve_dict<'a>(&'a self, value: &'a PdfValue) -> PdfResult<&'a PdfDictionary> {
        self.resolve(value)?
            .as_dictionary()
            .ok_or_else(|| PdfError::Corrupt("expected dictionary value".to_string()))
    }

    pub fn allocate_object_ref(&mut self) -> ObjectRef {
        self.max_object_number += 1;
        ObjectRef::new(self.max_object_number, 0)
    }

    /// Lets `change` change one object while it is out of the file, so that it
    /// can change others too. An object that stays what it was stays shared.
    /// `None` when there is no such object.
    pub fn change_outside<T>(
        &mut self,
        object_ref: ObjectRef,
        change: impl FnOnce(&mut Self, &mut PdfObject) -> T,
    ) -> Option<T> {
        let shared = self.objects.0.get(&object_ref)?;
        if Arc::strong_count(shared) > 1 && !keep(copy_memory(shared)) {
            return None;
        }
        let shared = self.objects.0.remove(&object_ref)?;
        let (mut object, shared) = match Arc::try_unwrap(shared) {
            Ok(own) => (own, None),
            Err(shared) => (PdfObject::clone(&shared), Some(shared)),
        };
        let result = change(self, &mut object);
        let object = match shared {
            Some(shared) if object == *shared => shared,
            _ => Arc::new(object),
        };
        self.objects.0.insert(object_ref, object);
        Some(result)
    }

    /// Makes `object` a part of the file. A call that has no memory left for
    /// it fails, see [`crate::limits`].
    pub fn insert_object(&mut self, object_ref: ObjectRef, object: PdfObject) {
        let data = match &object {
            PdfObject::Stream(stream) => stream.data.len(),
            PdfObject::Value(_) => 0,
        };
        if !keep(copy_memory(&object) + data) {
            return;
        }
        self.max_object_number = self.max_object_number.max(object_ref.object_number);
        self.objects.insert(object_ref, object);
    }
}

#[cfg(test)]
mod tests {
    use super::{PdfDictionary, PdfValue, SharedDictionary};

    #[test]
    fn a_change_to_a_shared_dictionary_stays_with_its_owner() {
        let page = SharedDictionary::from(PdfDictionary::from([("A".to_string(), PdfValue::Null)]));
        let mut other = page.clone();
        assert!(std::ptr::eq(&*page, &*other), "nothing is copied yet");
        other.insert("B".to_string(), PdfValue::Null);
        assert_eq!((page.len(), other.len()), (1, 2));
    }
}
