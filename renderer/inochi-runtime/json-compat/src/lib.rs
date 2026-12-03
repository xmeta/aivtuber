//! Narrow, safe compatibility layer for the pinned Inox2D JSON API.
//! No json-rust source or parser is linked. All parsing is serde_json.
#![forbid(unsafe_code)]

pub type Error = serde_json::Error;

pub mod object {
    pub type Object = std::collections::BTreeMap<String, super::JsonValue>;
}

pub mod number {
    #[derive(Clone, Debug)]
    pub struct Number(pub(crate) serde_json::Number);

    impl From<Number> for f64 {
        fn from(n: Number) -> Self { n.0.as_f64().expect("finite JSON number") }
    }
    impl From<Number> for f32 {
        fn from(n: Number) -> Self { f64::from(n) as f32 }
    }
    macro_rules! integer {
        ($access:ident; $($ty:ty),+) => {$(
            impl TryFrom<Number> for $ty {
                type Error = ();
                fn try_from(n: Number) -> Result<Self, Self::Error> {
                    n.0.$access().and_then(|v| Self::try_from(v).ok()).ok_or(())
                }
            }
        )+};
    }
    integer!(as_u64; u8, u16, u32, u64, usize);
    integer!(as_i64; i8, i16, i32, i64, isize);
}

#[derive(Clone, Debug)]
pub enum JsonValue {
    Null,
    Boolean(bool),
    String(String),
    Number(number::Number),
    Array(Vec<JsonValue>),
    Object(object::Object),
}

impl JsonValue {
    pub fn as_str(&self) -> Option<&str> {
        if let Self::String(v) = self { Some(v) } else { None }
    }
    pub fn as_number(&self) -> Option<number::Number> {
        if let Self::Number(v) = self { Some(v.clone()) } else { None }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Boolean(v) = self { Some(*v) } else { None }
    }
    pub fn as_f32(&self) -> Option<f32> {
        self.as_number().map(Into::into).filter(|v: &f32| v.is_finite())
    }
    pub fn as_u32(&self) -> Option<u32> {
        self.as_number()?.try_into().ok()
    }
    pub fn is_null(&self) -> bool { matches!(self, Self::Null) }
    pub fn members(&self) -> std::slice::Iter<'_, Self> {
        if let Self::Array(v) = self { v.iter() } else { [].iter() }
    }
}

impl From<serde_json::Value> for JsonValue {
    fn from(v: serde_json::Value) -> Self {
        use serde_json::Value as V;
        match v {
            V::Null => Self::Null,
            V::Bool(b) => Self::Boolean(b),
            V::String(s) => Self::String(s),
            V::Number(n) => Self::Number(number::Number(n)),
            V::Array(a) => Self::Array(a.into_iter().map(Into::into).collect()),
            V::Object(o) => Self::Object(o.into_iter().map(|(k,v)| (k,v.into())).collect()),
        }
    }
}

impl From<JsonValue> for serde_json::Value {
    fn from(v: JsonValue) -> Self {
        match v {
            JsonValue::Null => Self::Null,
            JsonValue::Boolean(b) => Self::Bool(b),
            JsonValue::String(s) => Self::String(s),
            JsonValue::Number(n) => Self::Number(n.0),
            JsonValue::Array(a) => Self::Array(a.into_iter().map(Into::into).collect()),
            JsonValue::Object(o) => Self::Object(o.into_iter().map(|(k,v)| (k,v.into())).collect()),
        }
    }
}

pub fn parse(text: &str) -> Result<JsonValue, Error> {
    serde_json::from_str::<serde_json::Value>(text).map(Into::into)
}

pub fn stringify_pretty(value: JsonValue, _spaces: u16) -> String {
    // Used only by Inox2D's VendorData Display implementation.
    serde_json::to_string_pretty(&serde_json::Value::from(value)).expect("valid JSON value")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers_and_object_round_trip_without_unchecked_conversions() {
        let value = parse(r#"{"a":[1,4294967296,0.25,-1,true,null,"x"]}"#).unwrap();
        let JsonValue::Object(object) = value.clone() else { panic!() };
        let a = object["a"].members().collect::<Vec<_>>();
        assert_eq!(a[0].as_u32(),Some(1));
        assert_eq!(a[1].as_u32(),None);
        assert_eq!(a[2].as_f32(),Some(0.25));
        assert_eq!(a[3].as_u32(),None);
        assert_eq!(a[4].as_bool(),Some(true));
        assert!(a[5].is_null());
        assert_eq!(a[6].as_str(),Some("x"));
        assert_eq!(serde_json::Value::from(value.clone()),serde_json::from_str::<serde_json::Value>(&stringify_pretty(value,2)).unwrap());
    }
}
