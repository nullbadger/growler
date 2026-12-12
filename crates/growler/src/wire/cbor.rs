use crate::schema::Limits;

use crate::wire::{
    error::{Error, ErrorCode},
    value::Value,
    Request, Response,
};

pub(crate) struct Decoder<'a> {
    limits: &'a Limits,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(limits: &'a Limits) -> Self {
        Self { limits }
    }

    pub(crate) fn decode_value(&self, bytes: &[u8]) -> Result<Value, Error> {
        self.read(bytes).map(|(value, _)| value)
    }

    pub(crate) fn decode_one(&self, bytes: &[u8]) -> Result<(Value, usize), Error> {
        if bytes.is_empty() {
            return Err(Error::envelope(ErrorCode::BadRequest, "truncated CBOR"));
        }
        let mut reader = Reader {
            input: bytes,
            pos: 0,
            depth: 0,
            limits: self.limits,
        };
        let value = reader.read_value()?;
        Ok((value, reader.pos))
    }

    pub(crate) fn decode_request(&self, bytes: &[u8]) -> Result<Request, Error> {
        let (value, _) = self.read(bytes)?;
        Request::from_value(value)
    }

    fn read(&self, bytes: &[u8]) -> Result<(Value, usize), Error> {
        if bytes.len() > self.limits.request_bytes {
            return Err(Error::envelope(ErrorCode::TooLarge, "request is too large"));
        }
        let mut reader = Reader {
            input: bytes,
            pos: 0,
            depth: 0,
            limits: self.limits,
        };
        let value = reader.read_value()?;
        if reader.pos != bytes.len() {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "trailing bytes after CBOR value",
            ));
        }
        Ok((value, reader.pos))
    }
}

struct Reader<'a> {
    input: &'a [u8],
    pos: usize,
    depth: u32,
    limits: &'a Limits,
}

impl Reader<'_> {
    fn read_value(&mut self) -> Result<Value, Error> {
        if self.depth > self.limits.cbor_depth {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "CBOR nesting exceeds the limit",
            ));
        }
        let initial = self.byte()?;
        let major = initial >> 5;
        let info = initial & 0x1f;
        if info == 31 {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "indefinite-length CBOR is not allowed",
            ));
        }
        if major == 7 {
            // Info 25–27 are float payloads, not integer arguments.
            return self.read_simple(info);
        }
        let argument = self.argument(info)?;
        match major {
            0 => Ok(Value::Int(i64::try_from(argument).map_err(|_| {
                Error::envelope(ErrorCode::BadRequest, "integer does not fit i64")
            })?)),
            1 => decode_negative(argument),
            2 => Ok(Value::Bytes(self.read_bytes(argument)?)),
            3 => {
                let bytes = self.read_bytes(argument)?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| Error::envelope(ErrorCode::BadRequest, "text is not UTF-8"))?;
                Ok(Value::Text(text))
            }
            4 => self.read_array(argument),
            5 => self.read_map(argument),
            6 => Err(Error::envelope(
                ErrorCode::BadRequest,
                "CBOR tags are not allowed",
            )),
            _ => Err(Error::envelope(
                ErrorCode::BadRequest,
                "invalid CBOR major type",
            )),
        }
    }

    fn read_array(&mut self, len: u64) -> Result<Value, Error> {
        self.enter()?;
        let len = usize::try_from(len)
            .map_err(|_| Error::envelope(ErrorCode::TooLarge, "array is too large"))?;
        let mut items = Vec::with_capacity(len.min(64));
        for _ in 0..len {
            items.push(self.read_value()?);
        }
        self.depth -= 1;
        Ok(Value::Array(items))
    }

    fn read_map(&mut self, len: u64) -> Result<Value, Error> {
        self.enter()?;
        let len = usize::try_from(len)
            .map_err(|_| Error::envelope(ErrorCode::TooLarge, "map is too large"))?;
        let mut entries = Vec::with_capacity(len.min(64));
        for _ in 0..len {
            let key = self.read_value()?;
            let Value::Text(key) = key else {
                return Err(Error::envelope(
                    ErrorCode::BadRequest,
                    "map keys must be text",
                ));
            };
            entries.push((key, self.read_value()?));
        }
        if let Some(key) = Value::duplicate_entry(&entries) {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                format!("duplicate map key `{key}`"),
            ));
        }
        self.depth -= 1;
        Ok(Value::Map(entries))
    }

    fn read_simple(&mut self, info: u8) -> Result<Value, Error> {
        match info {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 => Ok(Value::Null),
            25 | 26 => Err(Error::envelope(
                ErrorCode::BadRequest,
                "float must be float64",
            )),
            27 => Ok(Value::Float(self.f64()?)),
            _ => Err(Error::envelope(
                ErrorCode::BadRequest,
                "unsupported CBOR simple value",
            )),
        }
    }

    fn enter(&mut self) -> Result<(), Error> {
        self.depth += 1;
        if self.depth > self.limits.cbor_depth {
            Err(Error::envelope(
                ErrorCode::BadRequest,
                "CBOR nesting exceeds the limit",
            ))
        } else {
            Ok(())
        }
    }

    fn argument(&mut self, info: u8) -> Result<u64, Error> {
        match info {
            0..=23 => Ok(u64::from(info)),
            24 => Ok(u64::from(self.byte()?)),
            25 => Ok(u64::from(self.u16()?)),
            26 => Ok(u64::from(self.u32()?)),
            27 => self.u64(),
            _ => Err(Error::envelope(
                ErrorCode::BadRequest,
                "reserved CBOR additional info",
            )),
        }
    }

    fn read_bytes(&mut self, len: u64) -> Result<Vec<u8>, Error> {
        let len = usize::try_from(len)
            .map_err(|_| Error::envelope(ErrorCode::TooLarge, "byte string is too large"))?;
        let remaining = self.input.len().saturating_sub(self.pos);
        if len > remaining {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "truncated CBOR byte string",
            ));
        }
        let bytes = self.input[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        let byte = *self
            .input
            .get(self.pos)
            .ok_or_else(|| Error::envelope(ErrorCode::BadRequest, "truncated CBOR"))?;
        self.pos += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, Error> {
        let hi = u16::from(self.byte()?);
        let lo = u16::from(self.byte()?);
        Ok((hi << 8) | lo)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok((u32::from(self.u16()?) << 16) | u32::from(self.u16()?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok((u64::from(self.u32()?) << 32) | u64::from(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64, Error> {
        Ok(f64::from_bits(self.u64()?))
    }
}

fn decode_negative(argument: u64) -> Result<Value, Error> {
    // CBOR major type 1 is -1 - argument. −2^63 is argument 2^63 - 1.
    let value = -1 - i128::from(argument);
    let value = i64::try_from(value)
        .map_err(|_| Error::envelope(ErrorCode::BadRequest, "negative integer does not fit i64"))?;
    Ok(Value::Int(value))
}

pub(crate) struct Encoder<'a> {
    limits: &'a Limits,
}

impl<'a> Encoder<'a> {
    pub(crate) fn new(limits: &'a Limits) -> Self {
        Self { limits }
    }

    pub(crate) fn encode_value(&self, value: &Value) -> Result<Vec<u8>, Error> {
        self.fits(value.encoded_len())?;
        if let Some(key) = value.duplicate_key() {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                format!("duplicate map key `{key}`"),
            ));
        }
        Ok(value.encode())
    }

    pub(crate) fn encode_response(&self, response: &Response) -> Result<Vec<u8>, Error> {
        self.fits(response.encoded_len())?;
        Ok(response.encode())
    }

    /// The size is known before a byte is written, so nothing over the limit is ever built.
    fn fits(&self, len: usize) -> Result<(), Error> {
        if len > self.limits.response_bytes {
            return Err(Error::envelope(
                ErrorCode::TooLarge,
                "response is too large",
            ));
        }
        Ok(())
    }
}

impl Value {
    /// Bytes this value takes on the wire.
    pub(crate) fn encoded_len(&self) -> usize {
        let mut writer = Writer(Count(0));
        writer.value(self);
        writer.0 .0
    }

    /// This value as CBOR, whatever its size.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut writer = Writer(Vec::with_capacity(self.encoded_len()));
        writer.value(self);
        writer.0
    }
}

impl Response {
    /// Bytes this envelope takes on the wire.
    pub(crate) fn encoded_len(&self) -> usize {
        let mut writer = Writer(Count(0));
        writer.response(self);
        writer.0 .0
    }

    /// This envelope as CBOR, whatever its size. A failure envelope is sent this way:
    /// it must go out even when the response limit is smaller than it.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut writer = Writer(Vec::with_capacity(self.encoded_len()));
        writer.response(self);
        writer.0
    }
}

/// Where encoded bytes go: into a buffer, or into a count. One writer serves
/// both, so the size of a value and its bytes cannot disagree.
trait Sink {
    fn put(&mut self, bytes: &[u8]);
}

impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }
}

struct Count(usize);

impl Sink for Count {
    fn put(&mut self, bytes: &[u8]) {
        self.0 += bytes.len();
    }
}

struct Writer<S>(S);

impl<S: Sink> Writer<S> {
    fn response(&mut self, response: &Response) {
        let entries = 3
            + u64::from(response.seq().is_some())
            + u64::from(response.data().is_some())
            + u64::from(response.error().is_some());
        self.header(5, entries);
        self.text("v");
        self.header(0, 1);
        self.text("id");
        self.text(response.id());
        self.text("status");
        self.text(response.status().as_str());
        if let Some(seq) = response.seq() {
            self.text("seq");
            self.header(0, seq);
        }
        if let Some(data) = response.data() {
            self.text("data");
            self.value(data);
        }
        if let Some(error) = response.error() {
            self.text("error");
            self.header(5, 2);
            self.text("code");
            self.text(error.code().as_str());
            self.text("message");
            self.text(error.message());
        }
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::Null => self.0.put(&[0xf6]),
            Value::Bool(false) => self.0.put(&[0xf4]),
            Value::Bool(true) => self.0.put(&[0xf5]),
            Value::Int(value) if *value >= 0 => self.header(0, *value as u64),
            // CBOR major type 1 carries -1 - value.
            Value::Int(value) => self.header(1, (-1 - i128::from(*value)) as u64),
            Value::Float(value) => {
                self.0.put(&[0xfb]);
                self.0.put(&value.to_bits().to_be_bytes());
            }
            Value::Text(text) => self.text(text),
            Value::Bytes(bytes) => {
                self.header(2, bytes.len() as u64);
                self.0.put(bytes);
            }
            Value::Array(items) => {
                self.header(4, items.len() as u64);
                for item in items {
                    self.value(item);
                }
            }
            Value::Map(entries) => {
                self.header(5, entries.len() as u64);
                for (key, value) in entries {
                    self.text(key);
                    self.value(value);
                }
            }
        }
    }

    fn text(&mut self, text: &str) {
        self.header(3, text.len() as u64);
        self.0.put(text.as_bytes());
    }

    fn header(&mut self, major: u8, argument: u64) {
        let prefix = major << 5;
        if argument < 24 {
            self.0.put(&[prefix | argument as u8]);
        } else if let Ok(argument) = u8::try_from(argument) {
            self.0.put(&[prefix | 24, argument]);
        } else if let Ok(argument) = u16::try_from(argument) {
            self.0.put(&[prefix | 25]);
            self.0.put(&argument.to_be_bytes());
        } else if let Ok(argument) = u32::try_from(argument) {
            self.0.put(&[prefix | 26]);
            self.0.put(&argument.to_be_bytes());
        } else {
            self.0.put(&[prefix | 27]);
            self.0.put(&argument.to_be_bytes());
        }
    }
}

/// Bytes of a CBOR head: the initial byte and the argument that follows it.
#[cfg_attr(not(feature = "exec"), allow(dead_code))]
pub(crate) fn head_len(argument: u64) -> usize {
    let mut writer = Writer(Count(0));
    writer.header(0, argument);
    writer.0 .0
}

/// Bytes of a text string, head included.
#[cfg_attr(not(feature = "exec"), allow(dead_code))]
pub(crate) fn text_len(text: &str) -> usize {
    head_len(text.len() as u64) + text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_of_a_value_is_the_size_of_its_bytes() {
        let edges = [
            0,
            23,
            24,
            255,
            256,
            65_535,
            65_536,
            u32::MAX as i64,
            i64::MAX,
        ];
        let mut values = vec![
            Value::Null,
            Value::Bool(true),
            Value::Float(1.5),
            Value::Bytes(vec![0; 300]),
            Value::Text("x".repeat(70_000)),
            Value::Array((0..30).map(Value::Int).collect()),
        ];
        for edge in edges {
            values.push(Value::Int(edge));
            values.push(Value::Int(-edge));
            values.push(Value::Int(-edge - 1));
        }
        values.push(Value::Int(i64::MIN));
        let nested = Value::Map(
            values
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("k{index}"), value.clone()))
                .collect(),
        );
        values.push(nested);
        let limits = Limits::new();
        for value in &values {
            let bytes = value.encode();
            assert_eq!(value.encoded_len(), bytes.len(), "{value:?}");
            assert_eq!(&Decoder::new(&limits).decode_value(&bytes).unwrap(), value);
        }
    }

    #[test]
    fn the_size_of_an_envelope_is_the_size_of_its_bytes() {
        let data = Value::Map(vec![("n".into(), Value::Int(1))]);
        let responses = [
            Response::ok("req", data.clone()),
            Response::partial("req", data).with_seq(70_000),
            Response::failure("req", ErrorCode::Timeout, "deadline").with_seq(1),
        ];
        for response in &responses {
            assert_eq!(response.encoded_len(), response.encode().len());
        }
    }

    #[test]
    fn a_response_over_the_limit_is_refused_and_a_failure_still_encodes() {
        let limits = Limits {
            response_bytes: 16,
            ..Limits::new()
        };
        let encoder = Encoder::new(&limits);
        let big = Response::ok("req", Value::Text("x".repeat(64)));
        assert_eq!(
            encoder.encode_response(&big).unwrap_err().code(),
            ErrorCode::TooLarge
        );
        let failure = Response::failure("req", ErrorCode::TooLarge, "response is too large");
        assert!(failure.encode().len() > 16);
    }
}
