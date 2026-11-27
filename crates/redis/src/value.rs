//! Protocol-independent reply values (RESP2 and RESP3).

use redis_protocol::resp3::types::OwnedFrame as F3;

/// A Redis reply, whichever protocol version produced it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Nil,
    Int(i64),
    Double(f64),
    Bool(bool),
    /// simple, bulk and verbatim strings, big numbers
    Bytes(Vec<u8>),
    /// arrays and sets
    Array(Vec<Value>),
    /// RESP3 maps (RESP2 servers return flat arrays instead)
    Map(Vec<(Value, Value)>),
    Error(String),
}

impl Value {
    pub fn into_bytes(self) -> Option<Vec<u8>> {
        match self {
            Value::Bytes(b) => Some(b),
            Value::Int(i) => Some(i.to_string().into_bytes()),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Bytes(b) => std::str::from_utf8(b).ok()?.parse().ok(),
            _ => None,
        }
    }

    /// Key/value pairs from a RESP3 map or a flat RESP2 array.
    pub fn into_pairs(self) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
        match self {
            Value::Map(m) => Some(m.into_iter().filter_map(|(k, v)| Some((k.into_bytes()?, v.into_bytes()?))).collect()),
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len() / 2);
                let mut it = items.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    out.push((k.into_bytes()?, v.into_bytes()?));
                }
                Some(out)
            }
            _ => None,
        }
    }
}

/// Whether a frame is an out-of-band RESP3 push (never a command reply).
pub(crate) fn is_push(f: &F3) -> bool {
    matches!(f, F3::Push { .. })
}

impl From<F3> for Value {
    fn from(f: F3) -> Self {
        match f {
            F3::BlobString { data, .. } | F3::SimpleString { data, .. } | F3::BigNumber { data, .. } => Value::Bytes(data),
            F3::VerbatimString { data, .. } => Value::Bytes(data),
            F3::ChunkedString(data) => Value::Bytes(data),
            F3::BlobError { data, .. } => Value::Error(String::from_utf8_lossy(&data).into_owned()),
            F3::SimpleError { data, .. } => Value::Error(data),
            F3::Boolean { data, .. } => Value::Bool(data),
            F3::Null => Value::Nil,
            F3::Number { data, .. } => Value::Int(data),
            F3::Double { data, .. } => Value::Double(data),
            F3::Array { data, .. } | F3::Push { data, .. } => Value::Array(data.into_iter().map(Value::from).collect()),
            F3::Set { data, .. } => Value::Array(data.into_iter().map(Value::from).collect()),
            F3::Map { data, .. } => Value::Map(data.into_iter().map(|(k, v)| (k.into(), v.into())).collect()),
            F3::Hello { .. } => Value::Nil,
        }
    }
}
