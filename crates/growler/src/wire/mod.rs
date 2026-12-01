//! CBOR envelopes and selection checking.

mod cbor;
mod check;
mod error;
mod selection;
mod value;

pub use check::{CheckedSelection, SelectionChecker, SlotFailure};
pub use error::{ErrorCode, WireError};
pub use selection::{Node, Selected, Selection};
pub use value::WireValue;

use crate::schema::Limits;

pub struct Codec {
    limits: Limits,
}

impl Codec {
    pub fn new(limits: Limits) -> Self {
        Self { limits }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn decode_request(&self, bytes: &[u8]) -> Result<Request, WireError> {
        self::cbor::Decoder::new(&self.limits).decode_request(bytes)
    }

    pub fn encode_response(&self, response: &Response) -> Result<Vec<u8>, WireError> {
        self::cbor::Encoder::new(&self.limits).encode_response(response)
    }

    pub fn encode_value(&self, value: &WireValue) -> Result<Vec<u8>, WireError> {
        self::cbor::Encoder::new(&self.limits).encode_value(value)
    }

    pub fn decode_value(&self, bytes: &[u8]) -> Result<WireValue, WireError> {
        self::cbor::Decoder::new(&self.limits).decode_value(bytes)
    }

    pub fn decode_one(&self, bytes: &[u8]) -> Result<(WireValue, usize), WireError> {
        self::cbor::Decoder::new(&self.limits).decode_one(bytes)
    }
}

#[derive(Debug)]
pub struct Request {
    id: String,
    select: Selection,
    idempotency: Option<String>,
    live: bool,
}

impl Request {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn select(&self) -> &Selection {
        &self.select
    }

    pub fn idempotency(&self) -> Option<&str> {
        self.idempotency.as_deref()
    }

    pub fn live(&self) -> bool {
        self.live
    }

    /// A unary `$root { __schema: true }` read. Not a user field.
    pub fn is_introspection(&self) -> bool {
        if self.live {
            return false;
        }
        let fields = self.select.fields();
        let [field] = fields else {
            return false;
        };
        field.schema_name() == "__schema"
            && field.key() == "__schema"
            && field.args().is_empty()
            && field.on().is_empty()
            && field.at().is_none()
            && field.slice().is_none()
            && self.idempotency.is_none()
            && field.failure().is_none()
            && matches!(field.node(), Node::Leaf)
    }

    pub(crate) fn new(
        id: String,
        select: Selection,
        idempotency: Option<String>,
        live: bool,
    ) -> Self {
        Self {
            id,
            select,
            idempotency,
            live,
        }
    }
}

pub struct Response {
    id: String,
    status: Status,
    data: Option<WireValue>,
    error: Option<ErrorBody>,
    seq: Option<u64>,
}

impl Response {
    pub fn introspection(id: impl Into<String>, schema: &str) -> Self {
        Self::ok(
            id,
            WireValue::Map(vec![(
                "__schema".into(),
                WireValue::Text(schema.to_owned()),
            )]),
        )
    }

    pub fn ok(id: impl Into<String>, data: WireValue) -> Self {
        Self {
            id: id.into(),
            status: Status::Ok,
            data: Some(data),
            error: None,
            seq: None,
        }
    }

    pub fn partial(id: impl Into<String>, data: WireValue) -> Self {
        Self {
            id: id.into(),
            status: Status::Partial,
            data: Some(data),
            error: None,
            seq: None,
        }
    }

    pub fn failure(id: impl Into<String>, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            status: Status::Error,
            data: None,
            error: Some(ErrorBody {
                code,
                message: message.into(),
            }),
            seq: None,
        }
    }

    pub fn with_seq(mut self, seq: u64) -> Self {
        self.seq = Some(seq);
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn data(&self) -> Option<&WireValue> {
        self.data.as_ref()
    }

    pub fn error(&self) -> Option<&ErrorBody> {
        self.error.as_ref()
    }

    pub fn seq(&self) -> Option<u64> {
        self.seq
    }
}

impl Request {
    pub fn from_value(value: WireValue) -> Result<Self, WireError> {
        let WireValue::Map(entries) = value else {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "request must be a map",
            ));
        };
        let find = |key: &str| {
            entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        };
        let version = find("v").and_then(WireValue::as_int);
        if version != Some(1) {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "unsupported protocol version",
            ));
        }
        let Some(id) = find("id").and_then(WireValue::as_text) else {
            return Err(WireError::envelope(ErrorCode::BadRequest, "missing id"));
        };
        let id_len = id.len();
        if !(1..=64).contains(&id_len) {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                "id must be 1 to 64 bytes",
            ));
        }
        let select = find("$root");
        let idempotency = match find("idempotency") {
            None => None,
            Some(WireValue::Text(text)) if (1..=128).contains(&text.len()) => Some(text.clone()),
            Some(_) => {
                return Err(WireError::envelope(
                    ErrorCode::BadRequest,
                    "idempotency must be 1 to 128 bytes of text",
                ));
            }
        };
        let live = match find("live") {
            None => false,
            Some(WireValue::Bool(value)) => *value,
            Some(_) => {
                return Err(WireError::envelope(
                    ErrorCode::BadRequest,
                    "live must be a bool",
                ));
            }
        };
        if let Some((key, _)) = entries
            .iter()
            .find(|(key, _)| !matches!(key.as_str(), "v" | "id" | "$root" | "idempotency" | "live"))
        {
            return Err(WireError::envelope(
                ErrorCode::BadRequest,
                format!("unknown request key `{key}`"),
            ));
        }
        let Some(select) = select else {
            return Err(WireError::envelope(ErrorCode::BadRequest, "missing $root"));
        };
        Ok(Self::new(
            id.to_owned(),
            Selection::from_value(select)?,
            idempotency,
            live,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    Partial,
    Error,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Error => "error",
        }
    }
}

pub struct ErrorBody {
    code: ErrorCode,
    message: String,
}

impl ErrorBody {
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use crate::schema::{Limits, Schema};

    use crate::wire::{Codec, ErrorCode, SelectionChecker, WireValue};

    fn library() -> Schema {
        Schema::parse(
            r#"
            scalar Id = bytes
            object Person { id: Id @key name: string friends: list<Person> }
            object Comment { id: Id @key body: string }
            object Book { id: Id @key title: string author: Person comments: list<Comment> }
            $root {
                book(id: Id) -> Book
                create(title: string, authorId: Id) -> Book @mutate
            }
            "#,
            &Limits::new(),
        )
        .expect("worked schema")
    }

    fn codec() -> Codec {
        Codec::new(Limits::new())
    }

    fn request(select: WireValue) -> WireValue {
        WireValue::Map(vec![
            ("v".into(), WireValue::Int(1)),
            ("id".into(), WireValue::Text("req-1".into())),
            ("$root".into(), select),
        ])
    }

    #[test]
    fn rejects_tags_indefinite_and_integer_keys() {
        let codec = codec();
        assert_eq!(
            codec.decode_request(&[0xc0, 0x00]).unwrap_err().code(),
            ErrorCode::BadRequest
        );
        assert_eq!(
            codec.decode_request(&[0x9f, 0xff]).unwrap_err().code(),
            ErrorCode::BadRequest
        );
        assert_eq!(
            codec
                .decode_request(&[0xa1, 0x01, 0x02])
                .unwrap_err()
                .code(),
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn round_trips_a_value_and_a_response() {
        let codec = codec();
        let value = WireValue::Map(vec![("name".into(), WireValue::Text("Ada".into()))]);
        let bytes = codec.encode_value(&value).unwrap();
        assert_eq!(codec.decode_value(&bytes).unwrap(), value);
        let response = crate::wire::Response::ok("req-1", value);
        let encoded = codec.encode_response(&response).unwrap();
        assert!(encoded.windows(3).any(|window| window == b"Ada"));
    }

    #[test]
    fn adversarial_cbor_does_not_panic() {
        let codec = codec();
        let samples: &[&[u8]] = &[
            &[],
            &[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0x3b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0xfb, 0x7f, 0xf0, 0, 0, 0, 0, 0, 0],
            &[0xf9, 0x3c, 0x00],
            &[0x61, 0xff],
            &[0x9f],
            &[0xc0, 0x00],
            &[0xa1, 0x61, 0x61, 0x01],
        ];
        for sample in samples {
            let _ = std::panic::catch_unwind(|| {
                let _ = codec.decode_value(sample);
            });
            assert!(
                std::panic::catch_unwind(|| codec.decode_value(sample)).is_ok(),
                "panic on {sample:?}"
            );
        }
    }

    #[test]
    fn i64_min_and_overlong_length_do_not_panic() {
        let codec = codec();
        let min = codec
            .decode_value(&[0x3b, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
            .unwrap();
        assert_eq!(min, WireValue::Int(i64::MIN));
        let encoded = codec.encode_value(&WireValue::Int(i64::MIN)).unwrap();
        assert_eq!(
            codec.decode_value(&encoded).unwrap(),
            WireValue::Int(i64::MIN)
        );
        let overflow = std::panic::catch_unwind(|| {
            codec.decode_value(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
        });
        assert!(overflow.is_ok());
        assert!(codec
            .decode_value(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])
            .is_err());
        assert!(codec.decode_value(&[0xf9, 0x3c, 0x00]).is_err());
        // argument 2^63 is −2^63 − 1, which does not fit i64.
        assert!(codec
            .decode_value(&[0x3b, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00])
            .is_err());
    }

    #[test]
    fn float64_round_trips() {
        let codec = codec();
        let value = WireValue::Map(vec![
            ("lat".into(), WireValue::Float(41.5)),
            ("lon".into(), WireValue::Float(-97.5)),
        ]);
        let bytes = codec.encode_value(&value).unwrap();
        assert_eq!(codec.decode_value(&bytes).unwrap(), value);
    }

    #[test]
    fn checks_nested_index_against_the_worked_schema() {
        let schema = library();
        let codec = codec();
        let select = WireValue::Map(vec![(
            "book".into(),
            WireValue::Map(vec![
                (
                    "$args".into(),
                    WireValue::Map(vec![("id".into(), WireValue::Bytes(vec![1, 2, 3, 4]))]),
                ),
                (
                    "author".into(),
                    WireValue::Map(vec![(
                        "friends".into(),
                        WireValue::Map(vec![
                            ("$at".into(), WireValue::Int(2)),
                            ("name".into(), WireValue::Bool(true)),
                        ]),
                    )]),
                ),
            ]),
        )]);
        let bytes = codec.encode_value(&request(select)).unwrap();
        let decoded = codec.decode_request(&bytes).unwrap();
        let checked = SelectionChecker::new(&schema).check(&decoded).unwrap();
        assert!(checked.is_clean(), "{:?}", checked.slots());
        assert!(!checked.is_live());
    }

    #[test]
    fn unknown_field_is_a_slot_error() {
        let schema = library();
        let codec = codec();
        let select = WireValue::Map(vec![("missing".into(), WireValue::Bool(true))]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(select)).unwrap())
            .unwrap();
        let checked = SelectionChecker::new(&schema).check(&decoded).unwrap();
        assert!(!checked.is_clean());
        assert!(checked.slots()[0].message().contains("unknown"));
    }

    #[test]
    fn live_mutate_is_an_envelope_error() {
        let schema = library();
        let codec = codec();
        let select = WireValue::Map(vec![(
            "create".into(),
            WireValue::Map(vec![
                (
                    "$args".into(),
                    WireValue::Map(vec![
                        ("title".into(), WireValue::Text("Dune".into())),
                        ("authorId".into(), WireValue::Bytes(vec![9])),
                    ]),
                ),
                ("title".into(), WireValue::Bool(true)),
                (
                    "comments".into(),
                    WireValue::Map(vec![
                        (
                            "$slice".into(),
                            WireValue::Array(vec![WireValue::Int(0), WireValue::Int(1)]),
                        ),
                        ("body".into(), WireValue::Bool(true)),
                    ]),
                ),
            ]),
        )]);
        let mut encoded = request(select);
        if let WireValue::Map(entries) = &mut encoded {
            entries.push(("live".into(), WireValue::Bool(true)));
        }
        let decoded = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap();
        let error = SelectionChecker::new(&schema).check(&decoded).unwrap_err();
        assert_eq!(error.code(), ErrorCode::BadSelection);
    }

    #[test]
    fn live_selection_over_the_cost_cap_is_rejected() {
        let schema = library();
        let codec = codec();
        let select = WireValue::Map(vec![(
            "book".into(),
            WireValue::Map(vec![
                (
                    "$args".into(),
                    WireValue::Map(vec![("id".into(), WireValue::Bytes(vec![1]))]),
                ),
                (
                    "comments".into(),
                    WireValue::Map(vec![
                        (
                            "$slice".into(),
                            WireValue::Array(vec![WireValue::Int(0), WireValue::Int(20)]),
                        ),
                        ("body".into(), WireValue::Bool(true)),
                    ]),
                ),
            ]),
        )]);
        let mut encoded = request(select);
        if let WireValue::Map(entries) = &mut encoded {
            entries.push(("live".into(), WireValue::Bool(true)));
        }
        let decoded = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap();
        let error = SelectionChecker::new(&schema).check(&decoded).unwrap_err();
        assert!(error.to_string().contains("live selection cost"), "{error}");
    }

    #[test]
    fn list_argument_must_be_an_array_and_on_requires_a_data_enum() {
        let schema = Schema::parse(
            r#"
            enum Role { guest member }
            enum State { ready checked { note: string } }
            object Book { id: int states: list<State> roles: list<Role> }
            $root {
              save(names: list<string>, role: Role) -> bool
              book() -> Book
            }
            "#,
            &Limits::new(),
        )
        .unwrap();
        let codec = codec();
        let bad_list = WireValue::Map(vec![(
            "save".into(),
            WireValue::Map(vec![(
                "$args".into(),
                WireValue::Map(vec![
                    ("names".into(), WireValue::Text("ada".into())),
                    ("role".into(), WireValue::Text("guest".into())),
                ]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(bad_list)).unwrap())
            .unwrap();
        let checked = SelectionChecker::new(&schema).check(&decoded).unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .any(|slot| slot.message().contains("wrong type")),
            "{:?}",
            checked.slots()
        );
        let on_list = WireValue::Map(vec![(
            "book".into(),
            WireValue::Map(vec![(
                "states".into(),
                WireValue::Map(vec![(
                    "$on".into(),
                    WireValue::Map(vec![("ready".into(), WireValue::Bool(true))]),
                )]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(on_list)).unwrap())
            .unwrap();
        let checked = SelectionChecker::new(&schema).check(&decoded).unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .all(|slot| !slot.message().contains("data enum")),
            "{:?}",
            checked.slots()
        );
        let on_unit_list = WireValue::Map(vec![(
            "book".into(),
            WireValue::Map(vec![(
                "roles".into(),
                WireValue::Map(vec![(
                    "$on".into(),
                    WireValue::Map(vec![("guest".into(), WireValue::Bool(true))]),
                )]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(on_unit_list)).unwrap())
            .unwrap();
        let checked = SelectionChecker::new(&schema).check(&decoded).unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .any(|slot| slot.message().contains("not legal on a list")),
            "{:?}",
            checked.slots()
        );
    }

    #[test]
    fn since_is_not_a_request_key() {
        let codec = codec();
        let mut encoded = request(WireValue::Map(vec![("ping".into(), WireValue::Bool(true))]));
        if let WireValue::Map(entries) = &mut encoded {
            entries.push(("since".into(), WireValue::Int(4)));
        }
        let error = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap_err();
        assert!(error.to_string().contains("unknown request key"));
    }
}
