use crate::wire::WireValue;

use crate::exec::Output;

/// Encode a Rust value as a wire scalar or struct map.
pub trait ToWire {
    fn to_wire(&self) -> WireValue;
}

/// Decode a wire value into a Rust input.
pub trait FromWire: Sized {
    #[allow(clippy::result_unit_err)]
    fn from_wire(value: &WireValue) -> Result<Self, ()>;
}

/// Project a value into an executor output. Objects and structs implement this.
pub trait Fill {
    fn fill(&self) -> Output;
}

/// Struct fields on the wire are maps, not executor outputs.
pub fn output_wire(output: Output) -> WireValue {
    match output {
        Output::Null => WireValue::Null,
        Output::Scalar(value) => value,
        Output::Struct(fields) => WireValue::Map(fields),
        Output::Enum { tag, body } => {
            let value = if body.is_empty() {
                WireValue::Null
            } else {
                WireValue::Map(
                    body.into_iter()
                        .map(|(key, value)| (key, output_wire(value)))
                        .collect(),
                )
            };
            WireValue::Map(vec![(tag, value)])
        }
        Output::List(items) => WireValue::Array(items.into_iter().map(output_wire).collect()),
        Output::Object { .. } | Output::Scope | Output::Error(_) => WireValue::Null,
    }
}

impl ToWire for bool {
    fn to_wire(&self) -> WireValue {
        WireValue::Bool(*self)
    }
}

impl ToWire for i64 {
    fn to_wire(&self) -> WireValue {
        WireValue::Int(*self)
    }
}

impl ToWire for f64 {
    fn to_wire(&self) -> WireValue {
        WireValue::Float(*self)
    }
}

impl ToWire for String {
    fn to_wire(&self) -> WireValue {
        WireValue::Text(self.clone())
    }
}

impl ToWire for Vec<u8> {
    fn to_wire(&self) -> WireValue {
        WireValue::Bytes(self.clone())
    }
}

impl FromWire for bool {
    fn from_wire(value: &WireValue) -> Result<Self, ()> {
        match value {
            WireValue::Bool(value) => Ok(*value),
            _ => Err(()),
        }
    }
}

impl FromWire for i64 {
    fn from_wire(value: &WireValue) -> Result<Self, ()> {
        value.as_int().ok_or(())
    }
}

impl FromWire for f64 {
    fn from_wire(value: &WireValue) -> Result<Self, ()> {
        match value {
            WireValue::Float(value) => Ok(*value),
            WireValue::Int(value) => Ok(*value as f64),
            _ => Err(()),
        }
    }
}

impl FromWire for String {
    fn from_wire(value: &WireValue) -> Result<Self, ()> {
        value.as_text().map(str::to_owned).ok_or(())
    }
}

impl FromWire for Vec<u8> {
    fn from_wire(value: &WireValue) -> Result<Self, ()> {
        match value {
            WireValue::Bytes(value) => Ok(value.clone()),
            _ => Err(()),
        }
    }
}
