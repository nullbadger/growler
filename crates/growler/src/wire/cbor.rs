use crate::schema::Limits;

use crate::wire::{
    error::{ErrorCode, WireError},
    value::WireValue,
    Request,
};

pub(crate) struct Decoder<'a> {
    limits: &'a Limits,
}

impl<'a> Decoder<'a> {
    pub(crate) fn new(limits: &'a Limits) -> Self {
        Self { limits }
    }

    pub(crate) fn decode_value(&self, bytes: &[u8]) -> Result<WireValue, WireError> {
        self.read(bytes).map(|(value, _)| value)
    }

    pub(crate) fn decode_one(&self, bytes: &[u8]) -> Result<(WireValue, usize), WireError> {
        if bytes.is_empty() {
            return Err(WireError::envelope(ErrorCode::BadRequest, "truncated CBOR"));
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

    pub(crate) fn decode_request(&self, bytes: &[u8]) -> Result<Request, WireError> {
        let (value, _) = self.read(bytes)?;
        Request::from_value(value)
    }

    fn read(&self, bytes: &[u8]) -> Result<(WireValue, usize), WireError> {
        if bytes.len() > self.limits.request_bytes {
            return Err(WireError::envelope(
                ErrorCode::TooLarge,
                "request is too large",
            ));
        }
        let mut reader = Reader {
            input: bytes,
            pos: 0,
            depth: 0,
            limits: self.limits,
        };
        let value = reader.read_value()?;
        if reader.pos != bytes.len() {
            return Err(WireError::envelope(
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
    fn read_value(&mut self) -> Result<WireValue, WireError> {
        if self.depth > self.limits.cbor_depth {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "CBOR nesting exceeds the limit",
            ));
        }
        let initial = self.byte()?;
        let major = initial >> 5;
        let info = initial & 0x1f;
        if info == 31 {
            return Err(WireError::envelope(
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
            0 => Ok(WireValue::Int(i64::try_from(argument).map_err(|_| {
                WireError::envelope(ErrorCode::BadRequest, "integer does not fit i64")
            })?)),
            1 => decode_negative(argument),
            2 => Ok(WireValue::Bytes(self.read_bytes(argument)?)),
            3 => {
                let bytes = self.read_bytes(argument)?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| WireError::envelope(ErrorCode::BadRequest, "text is not UTF-8"))?;
                Ok(WireValue::Text(text))
            }
            4 => self.read_array(argument),
            5 => self.read_map(argument),
            6 => Err(WireError::envelope(
                ErrorCode::BadRequest,
                "CBOR tags are not allowed",
            )),
            _ => Err(WireError::envelope(
                ErrorCode::BadRequest,
                "invalid CBOR major type",
            )),
        }
    }

    fn read_array(&mut self, len: u64) -> Result<WireValue, WireError> {
        self.enter()?;
        let len = usize::try_from(len)
            .map_err(|_| WireError::envelope(ErrorCode::TooLarge, "array is too large"))?;
        let mut items = Vec::with_capacity(len.min(64));
        for _ in 0..len {
            items.push(self.read_value()?);
        }
        self.depth -= 1;
        Ok(WireValue::Array(items))
    }

    fn read_map(&mut self, len: u64) -> Result<WireValue, WireError> {
        self.enter()?;
        let len = usize::try_from(len)
            .map_err(|_| WireError::envelope(ErrorCode::TooLarge, "map is too large"))?;
        let mut entries = Vec::with_capacity(len.min(64));
        for _ in 0..len {
            let key = self.read_value()?;
            let WireValue::Text(key) = key else {
                return Err(WireError::envelope(
                    ErrorCode::BadRequest,
                    "map keys must be text",
                ));
            };
            if entries.iter().any(|(existing, _)| existing == &key) {
                return Err(WireError::envelope(
                    ErrorCode::BadRequest,
                    format!("duplicate map key `{key}`"),
                ));
            }
            entries.push((key, self.read_value()?));
        }
        self.depth -= 1;
        Ok(WireValue::Map(entries))
    }

    fn read_simple(&mut self, info: u8) -> Result<WireValue, WireError> {
        match info {
            20 => Ok(WireValue::Bool(false)),
            21 => Ok(WireValue::Bool(true)),
            22 => Ok(WireValue::Null),
            25 | 26 => Err(WireError::envelope(
                ErrorCode::BadRequest,
                "float must be float64",
            )),
            27 => Ok(WireValue::Float(self.f64()?)),
            _ => Err(WireError::envelope(
                ErrorCode::BadRequest,
                "unsupported CBOR simple value",
            )),
        }
    }

    fn enter(&mut self) -> Result<(), WireError> {
        self.depth += 1;
        if self.depth > self.limits.cbor_depth {
            Err(WireError::envelope(
                ErrorCode::BadRequest,
                "CBOR nesting exceeds the limit",
            ))
        } else {
            Ok(())
        }
    }

    fn argument(&mut self, info: u8) -> Result<u64, WireError> {
        match info {
            0..=23 => Ok(u64::from(info)),
            24 => Ok(u64::from(self.byte()?)),
            25 => Ok(u64::from(self.u16()?)),
            26 => Ok(u64::from(self.u32()?)),
            27 => self.u64(),
            _ => Err(WireError::envelope(
                ErrorCode::BadRequest,
                "reserved CBOR additional info",
            )),
        }
    }

    fn read_bytes(&mut self, len: u64) -> Result<Vec<u8>, WireError> {
        let len = usize::try_from(len)
            .map_err(|_| WireError::envelope(ErrorCode::TooLarge, "byte string is too large"))?;
        let remaining = self.input.len().saturating_sub(self.pos);
        if len > remaining {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "truncated CBOR byte string",
            ));
        }
        let bytes = self.input[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8, WireError> {
        let byte = *self
            .input
            .get(self.pos)
            .ok_or_else(|| WireError::envelope(ErrorCode::BadRequest, "truncated CBOR"))?;
        self.pos += 1;
        Ok(byte)
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        let hi = u16::from(self.byte()?);
        let lo = u16::from(self.byte()?);
        Ok((hi << 8) | lo)
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        Ok((u32::from(self.u16()?) << 16) | u32::from(self.u16()?))
    }

    fn u64(&mut self) -> Result<u64, WireError> {
        Ok((u64::from(self.u32()?) << 32) | u64::from(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64, WireError> {
        Ok(f64::from_bits(self.u64()?))
    }
}

fn decode_negative(argument: u64) -> Result<WireValue, WireError> {
    // CBOR major type 1 is -1 - argument. −2^63 is argument 2^63 - 1.
    let value = -1 - i128::from(argument);
    let value = i64::try_from(value).map_err(|_| {
        WireError::envelope(ErrorCode::BadRequest, "negative integer does not fit i64")
    })?;
    Ok(WireValue::Int(value))
}

pub(crate) struct Encoder<'a> {
    limits: &'a Limits,
}

impl<'a> Encoder<'a> {
    pub(crate) fn new(limits: &'a Limits) -> Self {
        Self { limits }
    }

    pub(crate) fn encode_value(&self, value: &WireValue) -> Result<Vec<u8>, WireError> {
        let mut writer = Writer::new(self.limits.response_bytes);
        writer.value(value)?;
        Ok(writer.out)
    }

    pub(crate) fn encode_response(
        &self,
        response: &crate::wire::Response,
    ) -> Result<Vec<u8>, WireError> {
        let mut writer = Writer::new(self.limits.response_bytes);
        writer.begin_map(response.encoded_len())?;
        writer.text_key("v")?;
        writer.int(1)?;
        writer.text_key("id")?;
        writer.text(response.id())?;
        writer.text_key("status")?;
        writer.text(response.status().as_str())?;
        if let Some(seq) = response.seq() {
            writer.text_key("seq")?;
            writer.int(seq)?;
        }
        if let Some(data) = response.data() {
            writer.text_key("data")?;
            writer.value(data)?;
        }
        if let Some(error) = response.error() {
            writer.text_key("error")?;
            writer.begin_map(2)?;
            writer.text_key("code")?;
            writer.text(error.code().as_str())?;
            writer.text_key("message")?;
            writer.text(error.message())?;
        }
        Ok(writer.out)
    }
}

struct Writer {
    out: Vec<u8>,
    limit: usize,
}

impl Writer {
    fn new(limit: usize) -> Self {
        Self {
            out: Vec::new(),
            limit,
        }
    }

    fn reserve(&self, extra: usize) -> Result<(), WireError> {
        if self.out.len().saturating_add(extra) > self.limit {
            return Err(WireError::envelope(
                ErrorCode::TooLarge,
                "response is too large",
            ));
        }
        Ok(())
    }
}

impl Writer {
    fn value(&mut self, value: &crate::wire::WireValue) -> Result<(), WireError> {
        match value {
            WireValue::Null => self.simple(22)?,
            WireValue::Bool(false) => self.simple(20)?,
            WireValue::Bool(true) => self.simple(21)?,
            WireValue::Int(value) => self.signed(*value)?,
            WireValue::Float(value) => self.float64(*value)?,
            WireValue::Text(text) => self.text(text)?,
            WireValue::Bytes(bytes) => {
                self.header(2, bytes.len() as u64)?;
                self.reserve(bytes.len())?;
                self.out.extend_from_slice(bytes);
            }
            WireValue::Array(items) => {
                self.header(4, items.len() as u64)?;
                for item in items {
                    self.value(item)?;
                }
            }
            WireValue::Map(entries) => {
                self.header(5, entries.len() as u64)?;
                for (key, value) in entries {
                    self.text(key)?;
                    self.value(value)?;
                }
            }
        }
        Ok(())
    }

    fn text_key(&mut self, key: &str) -> Result<(), WireError> {
        self.text(key)
    }

    fn text(&mut self, text: &str) -> Result<(), WireError> {
        self.header(3, text.len() as u64)?;
        self.reserve(text.len())?;
        self.out.extend_from_slice(text.as_bytes());
        Ok(())
    }

    fn signed(&mut self, value: i64) -> Result<(), WireError> {
        if value >= 0 {
            self.header(0, value as u64)
        } else {
            let argument = (-1 - i128::from(value)) as u64;
            self.header(1, argument)
        }
    }

    fn int(&mut self, value: u64) -> Result<(), WireError> {
        self.header(0, value)
    }

    fn float64(&mut self, value: f64) -> Result<(), WireError> {
        self.reserve(9)?;
        self.out.push(0xfb);
        self.out.extend_from_slice(&value.to_bits().to_be_bytes());
        Ok(())
    }

    fn simple(&mut self, value: u8) -> Result<(), WireError> {
        self.reserve(1)?;
        self.out.push(0xe0 | value);
        Ok(())
    }

    fn begin_map(&mut self, len: u64) -> Result<(), WireError> {
        self.header(5, len)
    }

    fn header(&mut self, major: u8, argument: u64) -> Result<(), WireError> {
        let prefix = major << 5;
        if argument < 24 {
            self.reserve(1)?;
            self.out.push(prefix | argument as u8);
        } else if argument <= u64::from(u8::MAX) {
            self.reserve(2)?;
            self.out.push(prefix | 24);
            self.out.push(argument as u8);
        } else if argument <= u64::from(u16::MAX) {
            self.reserve(3)?;
            self.out.push(prefix | 25);
            self.out.extend_from_slice(&(argument as u16).to_be_bytes());
        } else if argument <= u64::from(u32::MAX) {
            self.reserve(5)?;
            self.out.push(prefix | 26);
            self.out.extend_from_slice(&(argument as u32).to_be_bytes());
        } else {
            self.reserve(9)?;
            self.out.push(prefix | 27);
            self.out.extend_from_slice(&argument.to_be_bytes());
        }
        Ok(())
    }
}

impl crate::wire::Response {
    fn encoded_len(&self) -> u64 {
        3 + u64::from(self.seq().is_some())
            + u64::from(self.data().is_some())
            + u64::from(self.error().is_some())
    }
}
