//! CBOR envelopes and selection checking.

mod cbor;
mod error;
pub mod selection;
mod value;

pub use error::{Error, ErrorCode};
pub use value::Value;

#[cfg(feature = "exec")]
pub(crate) use cbor::{head_len, text_len};

use crate::schema::Limits;

use selection::{Body, Node, Selection};

/// Reads and writes the CBOR subset of the protocol, under the byte and depth limits.
pub struct Codec {
    limits: Limits,
}

impl Codec {
    /// A codec with these limits.
    pub fn new(limits: Limits) -> Self {
        Self { limits }
    }

    /// The limits this codec enforces.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Decode a request envelope and its selection.
    pub fn decode_request(&self, bytes: &[u8]) -> Result<Request, Error> {
        self::cbor::Decoder::new(&self.limits).decode_request(bytes)
    }

    /// Encode a response envelope. `too_large` when it is over the response byte limit.
    pub fn encode_response(&self, response: &Response) -> Result<Vec<u8>, Error> {
        self::cbor::Encoder::new(&self.limits).encode_response(response)
    }

    /// Encode one value. A repeated map key is `bad_request`.
    pub fn encode_value(&self, value: &Value) -> Result<Vec<u8>, Error> {
        self::cbor::Encoder::new(&self.limits).encode_value(value)
    }

    /// Decode exactly one value. Trailing bytes are an error.
    pub fn decode_value(&self, bytes: &[u8]) -> Result<Value, Error> {
        self::cbor::Decoder::new(&self.limits).decode_value(bytes)
    }

    /// Decode the first value of a sequence and say how many bytes it took.
    pub fn decode_one(&self, bytes: &[u8]) -> Result<(Value, usize), Error> {
        self::cbor::Decoder::new(&self.limits).decode_one(bytes)
    }
}

/// How a request wants its answer.
///
/// A live call re-executes its selection, so it cannot contain a write, and a
/// key that names one write has no meaning on it. `K` is what a unary call
/// knows about its idempotency key.
#[derive(Clone, Debug)]
pub(crate) enum Mode<K> {
    /// One response.
    Unary { key: Option<K> },
    /// `live: true`: a stream of snapshots.
    Live,
}

/// A decoded request envelope.
#[derive(Debug)]
pub struct Request {
    id: String,
    select: Selection,
    mode: Mode<String>,
}

impl Request {
    /// The request id, echoed in the response.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The `$root` selection as it arrived.
    pub fn select(&self) -> &Selection {
        &self.select
    }

    /// The idempotency key, when the request carries one. A live request never does.
    pub fn idempotency(&self) -> Option<&str> {
        match &self.mode {
            Mode::Unary { key } => key.as_deref(),
            Mode::Live => None,
        }
    }

    /// True for `live: true`.
    pub fn live(&self) -> bool {
        matches!(self.mode, Mode::Live)
    }

    pub(crate) fn mode(&self) -> &Mode<String> {
        &self.mode
    }

    /// A unary `$root { __schema: true }` read. Not a user field.
    pub fn is_introspection(&self) -> bool {
        let [field] = self.select.fields() else {
            return false;
        };
        let whole = match field.body() {
            Body::Asked(asked) => {
                asked.target().is_none()
                    && asked.args().is_empty()
                    && asked.part().is_none()
                    && matches!(asked.node(), Node::Leaf)
            }
            Body::Refused(_) => false,
        };
        whole && field.key() == "__schema" && matches!(self.mode, Mode::Unary { key: None })
    }

    /// Read a request envelope from a decoded value.
    pub fn from_value(value: Value) -> Result<Self, Error> {
        let refuse = |message: &str| Err(Error::envelope(ErrorCode::BadRequest, message));
        let Value::Map(entries) = value else {
            return refuse("request must be a map");
        };
        // A value that did not come out of the decoder may repeat a key.
        if let Some(key) = Value::duplicate_entry(&entries) {
            return refuse(&format!("duplicate map key `{key}`"));
        }
        let find = |key: &str| {
            entries
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value)
        };
        if find("v").and_then(Value::as_int) != Some(1) {
            return refuse("unsupported protocol version");
        }
        let Some(id) = find("id").and_then(Value::as_text) else {
            return refuse("missing id");
        };
        if !(1..=64).contains(&id.len()) {
            return refuse("id must be 1 to 64 bytes");
        }
        let key = match find("idempotency") {
            None => None,
            Some(Value::Text(text)) if (1..=128).contains(&text.len()) => Some(text.clone()),
            Some(_) => return refuse("idempotency must be 1 to 128 bytes of text"),
        };
        let mode = match (find("live"), key) {
            (None | Some(Value::Bool(false)), key) => Mode::Unary { key },
            (Some(Value::Bool(true)), None) => Mode::Live,
            (Some(Value::Bool(true)), Some(_)) => {
                return refuse("a live request takes no idempotency key");
            }
            (Some(_), _) => return refuse("live must be a bool"),
        };
        if let Some((key, _)) = entries
            .iter()
            .find(|(key, _)| !matches!(key.as_str(), "v" | "id" | "$root" | "idempotency" | "live"))
        {
            return refuse(&format!("unknown request key `{key}`"));
        }
        let Some(select) = find("$root") else {
            return refuse("missing $root");
        };
        Ok(Self {
            id: id.to_owned(),
            select: Selection::from_value(select)?,
            mode,
        })
    }
}

/// A response envelope: data with a status, or an envelope failure.
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    id: String,
    outcome: Outcome,
    seq: Option<u64>,
}

/// How a call ended. There is data, or there is an envelope error: never both.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    /// The call ran. `partial`: at least one slot is `$error`.
    Ran { data: Value, partial: bool },
    /// An envelope failure. There is no data.
    Failed(ErrorBody),
}

impl Response {
    fn new(id: impl Into<String>, outcome: Outcome) -> Self {
        Self {
            id: id.into(),
            outcome,
            seq: None,
        }
    }

    /// The answer to `__schema: true`: the schema text at `data.__schema`.
    pub fn introspection(id: impl Into<String>, schema: &str) -> Self {
        Self::ok(
            id,
            Value::Map(vec![("__schema".into(), Value::Text(schema.to_owned()))]),
        )
    }

    /// Build an executor response from the map under `data.$root`. Derive
    /// `partial` from slot errors, including those in lists. This checks the
    /// response format; the executor remains responsible for its schema.
    pub fn from_root(id: impl Into<String>, root: Value) -> Result<Self, Error> {
        let id = id.into();
        if !(1..=64).contains(&id.len()) {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "id must be 1 to 64 bytes",
            ));
        }
        if !matches!(&root, Value::Map(entries) if !entries.is_empty()) {
            return Err(Error::envelope(
                ErrorCode::BadRequest,
                "response root must be a nonempty map",
            ));
        }
        let partial = root.check_slots()?;
        let data = Value::Map(vec![("$root".into(), root)]);
        Ok(Self::new(id, Outcome::Ran { data, partial }))
    }

    /// The built-in executor already counted errors while binding the plan.
    pub(crate) fn ok(id: impl Into<String>, data: Value) -> Self {
        let partial = false;
        Self::new(id, Outcome::Ran { data, partial })
    }

    /// A call that ran and has at least one `$error` slot.
    pub(crate) fn partial(id: impl Into<String>, data: Value) -> Self {
        let partial = true;
        Self::new(id, Outcome::Ran { data, partial })
    }

    /// A call that ran and whose data does not fit the response byte limit.
    /// None of the data is sent: `data.$root` is `$error` / `too_large`.
    pub fn too_large(id: impl Into<String>) -> Self {
        let error = Value::Map(vec![
            (
                "code".into(),
                Value::Text(ErrorCode::TooLarge.as_str().into()),
            ),
            (
                "message".into(),
                Value::Text("response is too large".into()),
            ),
        ]);
        let root = Value::Map(vec![("$error".into(), error)]);
        Self::partial(id, Value::Map(vec![("$root".into(), root)]))
    }

    /// An envelope failure. There is no data.
    pub fn failure(id: impl Into<String>, code: ErrorCode, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::new(id, Outcome::Failed(ErrorBody { code, message }))
    }

    /// Number this response as an item of a live stream.
    pub fn with_seq(mut self, seq: u64) -> Self {
        self.seq = Some(seq);
        self
    }

    /// The id of the request this answers.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// `ok`, `partial`, or `error`.
    pub fn status(&self) -> Status {
        match self.outcome {
            Outcome::Ran { partial: false, .. } => Status::Ok,
            Outcome::Ran { partial: true, .. } => Status::Partial,
            Outcome::Failed(_) => Status::Error,
        }
    }

    /// The data. `None` for an envelope failure.
    pub fn data(&self) -> Option<&Value> {
        match &self.outcome {
            Outcome::Ran { data, .. } => Some(data),
            Outcome::Failed(_) => None,
        }
    }

    /// The envelope error. `None` when the call ran.
    pub fn error(&self) -> Option<&ErrorBody> {
        match &self.outcome {
            Outcome::Ran { .. } => None,
            Outcome::Failed(error) => Some(error),
        }
    }

    /// The position in a live stream.
    pub fn seq(&self) -> Option<u64> {
        self.seq
    }

    /// The HTTP status this response travels with: 200 for a call that ran,
    /// and the status of its code for an envelope failure.
    pub fn http_status(&self) -> u16 {
        self.error().map_or(200, |error| error.code.http_status())
    }
}

/// The `status` of a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The call ran and no slot failed.
    Ok,
    /// The call ran and at least one slot is `$error`.
    Partial,
    /// An envelope failure. There is no data.
    Error,
}

impl Status {
    /// The status as it is written on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Partial => "partial",
            Self::Error => "error",
        }
    }
}

/// The error of an envelope failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorBody {
    code: ErrorCode,
    message: String,
}

impl ErrorBody {
    /// The protocol code.
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// The message, without the code.
    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use crate::schema::{Limits, Schema};

    use crate::wire::selection;
    use crate::wire::{Codec, ErrorCode, Value};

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

    fn request(select: Value) -> Value {
        Value::Map(vec![
            ("v".into(), Value::Int(1)),
            ("id".into(), Value::Text("req-1".into())),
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
        let value = Value::Map(vec![("name".into(), Value::Text("Ada".into()))]);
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
        assert_eq!(min, Value::Int(i64::MIN));
        let encoded = codec.encode_value(&Value::Int(i64::MIN)).unwrap();
        assert_eq!(codec.decode_value(&encoded).unwrap(), Value::Int(i64::MIN));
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
        let value = Value::Map(vec![
            ("lat".into(), Value::Float(41.5)),
            ("lon".into(), Value::Float(-97.5)),
        ]);
        let bytes = codec.encode_value(&value).unwrap();
        assert_eq!(codec.decode_value(&bytes).unwrap(), value);
    }

    #[test]
    fn checks_nested_index_against_the_worked_schema() {
        let schema = library();
        let codec = codec();
        let select = Value::Map(vec![(
            "book".into(),
            Value::Map(vec![
                (
                    "$args".into(),
                    Value::Map(vec![("id".into(), Value::Bytes(vec![1, 2, 3, 4]))]),
                ),
                (
                    "author".into(),
                    Value::Map(vec![(
                        "friends".into(),
                        Value::Map(vec![
                            ("$at".into(), Value::Int(2)),
                            ("name".into(), Value::Bool(true)),
                        ]),
                    )]),
                ),
            ]),
        )]);
        let bytes = codec.encode_value(&request(select)).unwrap();
        let decoded = codec.decode_request(&bytes).unwrap();
        let checked = selection::Checker::new(&schema).check(&decoded).unwrap();
        assert!(checked.is_clean(), "{:?}", checked.slots());
        assert!(!checked.is_live());
    }

    #[test]
    fn unknown_field_is_a_slot_error() {
        let schema = library();
        let codec = codec();
        let select = Value::Map(vec![("missing".into(), Value::Bool(true))]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(select)).unwrap())
            .unwrap();
        let checked = selection::Checker::new(&schema).check(&decoded).unwrap();
        assert!(!checked.is_clean());
        assert!(checked.slots()[0].message().contains("unknown"));
    }

    #[test]
    fn live_mutate_is_an_envelope_error() {
        let schema = library();
        let codec = codec();
        let select = Value::Map(vec![(
            "create".into(),
            Value::Map(vec![
                (
                    "$args".into(),
                    Value::Map(vec![
                        ("title".into(), Value::Text("Dune".into())),
                        ("authorId".into(), Value::Bytes(vec![9])),
                    ]),
                ),
                ("title".into(), Value::Bool(true)),
                (
                    "comments".into(),
                    Value::Map(vec![
                        (
                            "$slice".into(),
                            Value::Array(vec![Value::Int(0), Value::Int(1)]),
                        ),
                        ("body".into(), Value::Bool(true)),
                    ]),
                ),
            ]),
        )]);
        let mut encoded = request(select);
        if let Value::Map(entries) = &mut encoded {
            entries.push(("live".into(), Value::Bool(true)));
        }
        let decoded = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap();
        let error = selection::Checker::new(&schema)
            .check(&decoded)
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::BadSelection);
    }

    #[test]
    fn live_selection_over_the_cost_cap_is_rejected() {
        let schema = library();
        let codec = codec();
        let select = Value::Map(vec![(
            "book".into(),
            Value::Map(vec![
                (
                    "$args".into(),
                    Value::Map(vec![("id".into(), Value::Bytes(vec![1]))]),
                ),
                (
                    "comments".into(),
                    Value::Map(vec![
                        (
                            "$slice".into(),
                            Value::Array(vec![Value::Int(0), Value::Int(20)]),
                        ),
                        ("body".into(), Value::Bool(true)),
                    ]),
                ),
            ]),
        )]);
        let mut encoded = request(select);
        if let Value::Map(entries) = &mut encoded {
            entries.push(("live".into(), Value::Bool(true)));
        }
        let decoded = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap();
        let error = selection::Checker::new(&schema)
            .check(&decoded)
            .unwrap_err();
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
        let bad_list = Value::Map(vec![(
            "save".into(),
            Value::Map(vec![(
                "$args".into(),
                Value::Map(vec![
                    ("names".into(), Value::Text("ada".into())),
                    ("role".into(), Value::Text("guest".into())),
                ]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(bad_list)).unwrap())
            .unwrap();
        let checked = selection::Checker::new(&schema).check(&decoded).unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .any(|slot| slot.message().contains("wrong type")),
            "{:?}",
            checked.slots()
        );
        let on_list = Value::Map(vec![(
            "book".into(),
            Value::Map(vec![(
                "states".into(),
                Value::Map(vec![(
                    "$on".into(),
                    Value::Map(vec![("ready".into(), Value::Bool(true))]),
                )]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(on_list)).unwrap())
            .unwrap();
        let checked = selection::Checker::new(&schema).check(&decoded).unwrap();
        assert!(
            checked
                .slots()
                .iter()
                .all(|slot| !slot.message().contains("data enum")),
            "{:?}",
            checked.slots()
        );
        let on_unit_list = Value::Map(vec![(
            "book".into(),
            Value::Map(vec![(
                "roles".into(),
                Value::Map(vec![(
                    "$on".into(),
                    Value::Map(vec![("guest".into(), Value::Bool(true))]),
                )]),
            )]),
        )]);
        let decoded = codec
            .decode_request(&codec.encode_value(&request(on_unit_list)).unwrap())
            .unwrap();
        let checked = selection::Checker::new(&schema).check(&decoded).unwrap();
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
    fn a_request_built_from_a_value_cannot_repeat_a_key() {
        use crate::wire::Request;
        let twice = |key: &str| {
            Value::Map(vec![
                (key.to_owned(), Value::Bool(true)),
                (key.to_owned(), Value::Bool(true)),
            ])
        };
        let refused = |envelope: Value, key: &str| {
            let error = Request::from_value(envelope).unwrap_err();
            assert_eq!(error.code(), ErrorCode::BadRequest);
            let expected = format!("duplicate map key `{key}`");
            assert_eq!(error.message(), expected);
        };
        // In the selection, where two keys would be two keys of the response.
        refused(request(twice("ping")), "ping");
        // In an argument value, at any depth.
        let args = Value::Map(vec![("a".into(), Value::Array(vec![twice("x")]))]);
        let call = Value::Map(vec![("$args".into(), args)]);
        refused(request(Value::Map(vec![("ping".into(), call)])), "x");
        // In the envelope.
        let mut envelope = request(Value::Map(vec![("ping".into(), Value::Bool(true))]));
        if let Value::Map(entries) = &mut envelope {
            entries.push(("id".into(), Value::Text("other".into())));
        }
        refused(envelope, "id");
    }

    #[test]
    fn a_request_is_unary_with_an_optional_key_or_live_without_one() {
        use crate::wire::Request;
        let build = |live: Option<Value>, key: Option<&str>| {
            let mut envelope = request(Value::Map(vec![("ping".into(), Value::Bool(true))]));
            if let Value::Map(entries) = &mut envelope {
                entries.extend(live.map(|live| ("live".to_owned(), live)));
                entries.extend(key.map(|key| ("idempotency".to_owned(), Value::Text(key.into()))));
            }
            Request::from_value(envelope)
        };
        let unary = build(None, Some("k")).unwrap();
        assert_eq!((unary.live(), unary.idempotency()), (false, Some("k")));
        let unary = build(Some(Value::Bool(false)), Some("k")).unwrap();
        assert_eq!((unary.live(), unary.idempotency()), (false, Some("k")));
        let live = build(Some(Value::Bool(true)), None).unwrap();
        assert_eq!((live.live(), live.idempotency()), (true, None));
        let both = build(Some(Value::Bool(true)), Some("k")).unwrap_err();
        assert_eq!(both.code(), ErrorCode::BadRequest);
        assert_eq!(both.message(), "a live request takes no idempotency key");
        assert_eq!(
            build(Some(Value::Int(1)), None).unwrap_err().message(),
            "live must be a bool"
        );
        assert!(build(None, Some("")).is_err());
        assert!(build(None, Some(&"k".repeat(129))).is_err());
    }

    #[test]
    fn introspection_is_exactly_schema_true() {
        use crate::wire::Request;
        let is = |root: Value, extra: Option<(&str, Value)>| {
            let mut envelope = request(root);
            if let Value::Map(entries) = &mut envelope {
                entries.extend(extra.map(|(key, value)| (key.to_owned(), value)));
            }
            Request::from_value(envelope).unwrap().is_introspection()
        };
        let schema = || Value::Map(vec![("__schema".into(), Value::Bool(true))]);
        assert!(is(schema(), None));
        assert!(!is(schema(), Some(("live", Value::Bool(true)))));
        assert!(!is(
            schema(),
            Some(("idempotency", Value::Text("k".into())))
        ));
        let alias = Value::Map(vec![("$field".into(), Value::Text("__schema".into()))]);
        assert!(!is(Value::Map(vec![("s".into(), alias.clone())]), None));
        assert!(!is(Value::Map(vec![("__schema".into(), alias)]), None));
        let two = Value::Map(vec![
            ("__schema".into(), Value::Bool(true)),
            ("ping".into(), Value::Bool(true)),
        ]);
        assert!(!is(two, None));
        let refused = Value::Map(vec![("__schema".into(), Value::Int(1))]);
        assert!(!is(refused, None));
    }

    #[test]
    fn a_response_is_data_or_an_error_and_never_both() {
        use crate::wire::{Response, Status};
        let data = Value::Map(vec![("n".into(), Value::Int(1))]);
        let ok = Response::ok("r", data.clone());
        assert_eq!(
            (ok.status(), ok.data(), ok.http_status()),
            (Status::Ok, Some(&data), 200)
        );
        assert!(ok.error().is_none());
        let partial = Response::partial("r", data.clone());
        assert_eq!(
            (partial.status(), partial.data()),
            (Status::Partial, Some(&data))
        );
        assert!(partial.error().is_none());
        let failure = Response::failure("r", ErrorCode::Conflict, "idempotency key");
        assert_eq!(
            (failure.status(), failure.data(), failure.http_status()),
            (Status::Error, None, 409)
        );
        let error = failure.error().unwrap();
        assert_eq!(
            (error.code(), error.message()),
            (ErrorCode::Conflict, "idempotency key")
        );
        // A call that ran and does not fit is still a call that ran.
        let large = Response::too_large("r");
        assert_eq!(
            (large.status(), large.http_status()),
            (Status::Partial, 200)
        );
        assert!(large.error().is_none());
    }

    #[test]
    fn a_custom_executor_cannot_choose_status_or_send_a_malformed_root() {
        use super::{Response, Status};
        let root = |value| Value::Map(vec![("list".into(), value)]);
        let slot = |code: &str, message: &str| {
            Value::Map(vec![(
                "$error".into(),
                Value::Map(vec![
                    ("code".into(), Value::Text(code.into())),
                    ("message".into(), Value::Text(message.into())),
                ]),
            )])
        };
        let clean = Response::from_root("r", root(Value::Null)).unwrap();
        assert_eq!(clean.status(), Status::Ok);
        assert_eq!(
            clean.data().unwrap().map_get("$root"),
            Some(&root(Value::Null))
        );
        let denied = slot("forbidden", "private");
        let partial = Response::from_root("r", root(Value::Array(vec![denied.clone()]))).unwrap();
        assert_eq!(partial.status(), Status::Partial);
        let duplicate = root(Value::Array(vec![
            denied,
            Value::Map(vec![("a".into(), Value::Null); 2]),
        ]));
        assert_eq!(
            codec().encode_value(&duplicate).unwrap_err().code(),
            ErrorCode::BadRequest
        );
        for bad in [
            duplicate,
            Value::Null,
            root(slot("oops", "")),
            root(slot("internal", "secret")),
            Value::Map(vec![
                ("$error".into(), Value::Null),
                ("ok".into(), Value::Null),
            ]),
        ] {
            assert!(Response::from_root("r", bad).is_err());
        }
    }

    #[test]
    fn since_is_not_a_request_key() {
        let codec = codec();
        let mut encoded = request(Value::Map(vec![("ping".into(), Value::Bool(true))]));
        if let Value::Map(entries) = &mut encoded {
            entries.push(("since".into(), Value::Int(4)));
        }
        let error = codec
            .decode_request(&codec.encode_value(&encoded).unwrap())
            .unwrap_err();
        assert!(error.to_string().contains("unknown request key"));
    }
}
