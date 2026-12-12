//! How Rust values meet the schema.
//!
//! The derive macros do not look at type names. They ask these traits, so a
//! type alias, a newtype, or a type from another crate maps the same way as
//! the built-in ones, and an unsupported type is a compile error.

use crate::wire::Value;

use crate::exec::{Error, Output};

/// The schema type of a Rust type, as schema text: `int`, `Flight`, `list<Flight>`, `string?`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no Growler schema type",
    label = "not a Growler type",
    note = "use bool, i64, f64, String, Vec<u8>, growler::exec::Timestamp, Option<T>, Vec<T>, or a type that derives `GrowlType`",
    note = "u8, u64, usize and isize are not accepted: a schema `int` is an i64"
)]
pub trait SchemaType {
    /// The schema text of this type.
    fn schema_type() -> String;
}

/// A value does not have the shape or the range of the Rust type it was read into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("value does not fit the type")]
pub struct Mismatch;

/// Encode a scalar as a wire value.
pub trait ToWire {
    /// This value on the wire.
    fn to_wire(&self) -> Value;
}

/// Decode an argument, or a member of one.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be read from a Growler value",
    note = "use bool, i64, f64, String, Vec<u8>, growler::exec::Timestamp, Option<T>, Vec<T>, or a type that derives `GrowlType`"
)]
pub trait FromWire: Sized {
    /// Read a value. `Err` when it has the wrong shape or is out of range.
    fn from_wire(value: &Value) -> Result<Self, Mismatch>;

    /// The value of an argument or member that was left out. Only `Option` has one.
    fn absent() -> Option<Self> {
        None
    }
}

/// Turn a value into what the executor walks. Every type a resolver may return implements this.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be sent as a Growler value",
    note = "use bool, i64, f64, String, Vec<u8>, growler::exec::Timestamp, Option<T>, Vec<T>, or a type that derives `GrowlType`"
)]
pub trait Fill {
    /// This value as executor output.
    fn fill(&self) -> Output;
}

/// Rebuild a value from an executor output. A field resolver gets its `&self` this way,
/// from the record its parent resolver returned.
pub trait FromOutput: Sized {
    /// Rebuild the value. `Err` when the output does not hold all of it.
    fn from_output(output: &Output) -> Result<Self, Mismatch>;

    /// The value of a member that was left out. Only `Option` has one.
    fn absent() -> Option<Self> {
        None
    }
}

/// What a resolver method may return: a value, or a `Result` of one.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be returned from a Growler resolver",
    note = "return a Growler value, or a `Result` of one whose error converts into `exec::Error`"
)]
pub trait Resolved {
    /// The output, or the error of the slot.
    fn resolved(self) -> Result<Output, Error>;
}

impl<T: Fill> Resolved for T {
    fn resolved(self) -> Result<Output, Error> {
        Ok(self.fill())
    }
}

impl<T: Fill, E: Into<Error>> Resolved for Result<T, E> {
    fn resolved(self) -> Result<Output, Error> {
        match self {
            Ok(value) => Ok(value.fill()),
            Err(error) => Err(error.into()),
        }
    }
}

/// Unix milliseconds. The schema type is `timestamp`, an integer on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub i64);

impl From<i64> for Timestamp {
    fn from(millis: i64) -> Self {
        Self(millis)
    }
}

impl From<Timestamp> for i64 {
    fn from(timestamp: Timestamp) -> Self {
        timestamp.0
    }
}

/// A member of a wire map. A missing member is `None` for an `Option` and an error otherwise.
#[doc(hidden)]
pub fn wire_member<T: FromWire>(entries: &[(String, Value)], name: &str) -> Result<T, Mismatch> {
    match entries.iter().find(|(key, _)| key == name) {
        Some((_, value)) => T::from_wire(value),
        None => <T as FromWire>::absent().ok_or(Mismatch),
    }
}

/// A member of a filled record or of a variant body.
#[doc(hidden)]
pub fn output_member<T: FromOutput>(
    filled: &[(String, Output)],
    name: &str,
) -> Result<T, Mismatch> {
    match filled.iter().find(|(key, _)| key == name) {
        Some((_, output)) => T::from_output(output),
        None => <T as FromOutput>::absent().ok_or(Mismatch),
    }
}

fn scalar<T: FromWire>(output: &Output) -> Result<T, Mismatch> {
    match output {
        Output::Scalar(value) => T::from_wire(value),
        _ => Err(Mismatch),
    }
}

macro_rules! scalar_type {
    ($ty:ty, $schema:literal) => {
        impl SchemaType for $ty {
            fn schema_type() -> String {
                $schema.to_owned()
            }
        }

        impl Fill for $ty {
            fn fill(&self) -> Output {
                Output::Scalar(self.to_wire())
            }
        }

        impl FromOutput for $ty {
            fn from_output(output: &Output) -> Result<Self, Mismatch> {
                scalar(output)
            }
        }
    };
}

macro_rules! int_type {
    ($($ty:ty),*) => {$(
        scalar_type!($ty, "int");

        impl ToWire for $ty {
            fn to_wire(&self) -> Value {
                Value::Int(i64::from(*self))
            }
        }

        impl FromWire for $ty {
            fn from_wire(value: &Value) -> Result<Self, Mismatch> {
                value
                    .as_int()
                    .and_then(|value| <$ty>::try_from(value).ok())
                    .ok_or(Mismatch)
            }
        }
    )*};
}

// `u8` is left out on purpose: `Vec<u8>` is `bytes`, not a list of integers.
int_type!(i8, i16, i32, i64, u16, u32);

scalar_type!(bool, "bool");
scalar_type!(f64, "float");
scalar_type!(f32, "float");
scalar_type!(String, "string");
scalar_type!(Vec<u8>, "bytes");
scalar_type!(Timestamp, "timestamp");

impl ToWire for bool {
    fn to_wire(&self) -> Value {
        Value::Bool(*self)
    }
}

impl FromWire for bool {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        match value {
            Value::Bool(value) => Ok(*value),
            _ => Err(Mismatch),
        }
    }
}

impl ToWire for f64 {
    fn to_wire(&self) -> Value {
        Value::Float(*self)
    }
}

impl FromWire for f64 {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        match value {
            Value::Float(value) => Ok(*value),
            Value::Int(value) => Ok(*value as f64),
            _ => Err(Mismatch),
        }
    }
}

impl ToWire for f32 {
    fn to_wire(&self) -> Value {
        Value::Float(f64::from(*self))
    }
}

impl FromWire for f32 {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        f64::from_wire(value).map(|value| value as f32)
    }
}

impl ToWire for String {
    fn to_wire(&self) -> Value {
        Value::Text(self.clone())
    }
}

impl FromWire for String {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        value.as_text().map(str::to_owned).ok_or(Mismatch)
    }
}

impl ToWire for Vec<u8> {
    fn to_wire(&self) -> Value {
        Value::Bytes(self.clone())
    }
}

impl FromWire for Vec<u8> {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        match value {
            Value::Bytes(value) => Ok(value.clone()),
            _ => Err(Mismatch),
        }
    }
}

impl ToWire for Timestamp {
    fn to_wire(&self) -> Value {
        Value::Int(self.0)
    }
}

impl FromWire for Timestamp {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        value.as_int().map(Self).ok_or(Mismatch)
    }
}

impl<T: SchemaType> SchemaType for Option<T> {
    fn schema_type() -> String {
        let inner = T::schema_type();
        if inner.ends_with('?') {
            inner
        } else {
            format!("{inner}?")
        }
    }
}

impl<T: Fill> Fill for Option<T> {
    fn fill(&self) -> Output {
        match self {
            Some(value) => value.fill(),
            None => Output::Null,
        }
    }
}

impl<T: FromWire> FromWire for Option<T> {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        match value {
            Value::Null => Ok(None),
            other => T::from_wire(other).map(Some),
        }
    }

    fn absent() -> Option<Self> {
        Some(None)
    }
}

impl<T: FromOutput> FromOutput for Option<T> {
    fn from_output(output: &Output) -> Result<Self, Mismatch> {
        match output {
            Output::Null | Output::Scalar(Value::Null) => Ok(None),
            other => T::from_output(other).map(Some),
        }
    }

    fn absent() -> Option<Self> {
        Some(None)
    }
}

impl<T: SchemaType> SchemaType for Vec<T> {
    fn schema_type() -> String {
        format!("list<{}>", T::schema_type())
    }
}

impl<T: Fill> Fill for Vec<T> {
    fn fill(&self) -> Output {
        Output::List(self.iter().map(Fill::fill).collect())
    }
}

/// A list whose elements can fail one by one. A failed element is `$error` at its index.
impl<T: Fill> Fill for Vec<Result<T, Error>> {
    fn fill(&self) -> Output {
        Output::List(
            self.iter()
                .map(|item| match item {
                    Ok(value) => value.fill(),
                    Err(error) => Output::Error(error.clone()),
                })
                .collect(),
        )
    }
}

impl<T: FromWire> FromWire for Vec<T> {
    fn from_wire(value: &Value) -> Result<Self, Mismatch> {
        match value {
            Value::Array(items) => items.iter().map(T::from_wire).collect(),
            _ => Err(Mismatch),
        }
    }
}

impl<T: FromOutput> FromOutput for Vec<T> {
    fn from_output(output: &Output) -> Result<Self, Mismatch> {
        match output {
            Output::List(items) => items.iter().map(T::from_output).collect(),
            Output::Scalar(Value::Array(items)) => items
                .iter()
                .map(|item| T::from_output(&Output::Scalar(item.clone())))
                .collect(),
            _ => Err(Mismatch),
        }
    }
}

impl<T: SchemaType, E> SchemaType for Result<T, E> {
    fn schema_type() -> String {
        T::schema_type()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_text_composes() {
        assert_eq!(<i32 as SchemaType>::schema_type(), "int");
        assert_eq!(<Vec<u8> as SchemaType>::schema_type(), "bytes");
        assert_eq!(
            <Option<Vec<String>> as SchemaType>::schema_type(),
            "list<string>?"
        );
        assert_eq!(<Option<Option<bool>> as SchemaType>::schema_type(), "bool?");
        assert_eq!(
            <Result<Vec<Timestamp>, Error> as SchemaType>::schema_type(),
            "list<timestamp>"
        );
    }

    #[test]
    fn narrow_integers_are_range_checked() {
        assert_eq!(i32::from_wire(&Value::Int(7)), Ok(7));
        assert_eq!(i32::from_wire(&Value::Int(i64::MAX)), Err(Mismatch));
        assert_eq!(u32::from_wire(&Value::Int(-1)), Err(Mismatch));
        assert_eq!(f32::from_wire(&Value::Int(2)), Ok(2.0));
    }

    #[test]
    fn optional_members_may_be_left_out() {
        let entries = vec![("name".to_owned(), Value::Text("Ada".into()))];
        assert_eq!(wire_member::<String>(&entries, "name"), Ok("Ada".into()));
        assert_eq!(wire_member::<Option<i64>>(&entries, "age"), Ok(None));
        assert_eq!(wire_member::<i64>(&entries, "age"), Err(Mismatch));
    }

    #[test]
    fn list_elements_keep_their_errors() {
        let items: Vec<Result<i64, Error>> = vec![
            Ok(1),
            Err(Error::new(crate::wire::ErrorCode::NotFound, "gone")),
        ];
        let Output::List(filled) = items.fill() else {
            panic!("list");
        };
        assert!(matches!(filled[1], Output::Error(_)));
    }
}
