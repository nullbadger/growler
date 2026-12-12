//! One object declared across several `#[object]` blocks and a renamed type.

#![cfg(feature = "macros")]

use growler::exec::idempotency;
use growler::exec::{AllowAll, Budget, Caller, Identity, Registered};
use growler::wire::selection;
use growler::wire::{Codec, Status, Value};
use growler::{exec, object, Engine, GrowlType, Limits, Schema};

#[derive(GrowlType)]
#[growl(object, name = "Account")]
struct AccountRow {
    #[growl(key)]
    id: i64,
    owner: String,
}

#[object]
impl AccountRow {
    #[growl(field)]
    async fn label(&self) -> String {
        format!("#{} {}", self.id, self.owner)
    }
}

mod billing {
    use super::AccountRow;

    #[growler::object]
    impl AccountRow {
        #[growl(field)]
        async fn balance(&self) -> i64 {
            self.id * 100
        }
    }
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn account(&self, id: i64) -> AccountRow {
        AccountRow {
            id,
            owner: "ada".into(),
        }
    }
}

mod admin {
    use super::Root;

    #[growler::object(root)]
    impl Root {
        async fn version(&self) -> String {
            "0.2".into()
        }
    }
}

#[test]
fn blocks_of_one_type_merge_and_the_type_name_is_honored() {
    let schema = Schema::registered(&Limits::new()).expect("schema");
    let printed = schema.print();
    assert!(
        printed.contains("object Account {\n  id: int @key\n  owner: string\n"),
        "{printed}"
    );
    assert!(printed.contains("  label: string\n"), "{printed}");
    assert!(printed.contains("  balance: int\n"), "{printed}");
    assert!(!printed.contains("AccountRow"), "{printed}");
    assert!(
        printed.contains("  account(id: int) -> Account\n"),
        "{printed}"
    );
    assert!(printed.contains("  version() -> string\n"), "{printed}");

    let codec = Codec::new(Limits::new());
    let request = Value::Map(vec![
        ("v".into(), Value::Int(1)),
        ("id".into(), Value::Text("t".into())),
        (
            "$root".into(),
            Value::Map(vec![
                ("version".into(), Value::Bool(true)),
                (
                    "account".into(),
                    Value::Map(vec![
                        (
                            "$args".into(),
                            Value::Map(vec![("id".into(), Value::Int(7))]),
                        ),
                        ("label".into(), Value::Bool(true)),
                        ("balance".into(), Value::Bool(true)),
                    ]),
                ),
            ]),
        ),
    ]);
    let request = codec
        .decode_request(&codec.encode_value(&request).unwrap())
        .unwrap();
    let checked = selection::Checker::new(&schema).check(&request).unwrap();
    assert!(checked.is_clean(), "{:?}", checked.slots());
    let mut engine = Engine::new(
        Registered,
        AllowAll,
        idempotency::Memory::default(),
        exec::Config::default(),
    );
    let response = growler::exec::drive(engine.execute(
        &checked,
        &Identity::Caller(Caller::new("ada").unwrap()),
        &Budget::new(100),
    ));
    assert_eq!(response.status(), Status::Ok, "{:?}", response.data());
    let rendered = format!("{:?}", response.data());
    assert!(rendered.contains("#7 ada"), "{rendered}");
    assert!(rendered.contains("Int(700)"), "{rendered}");
    assert!(rendered.contains("0.2"), "{rendered}");
}
