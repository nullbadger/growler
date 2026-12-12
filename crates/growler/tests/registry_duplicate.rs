//! Two Rust types that claim one schema name. Registration is per binary, so
//! this case has a test binary to itself.

#![cfg(feature = "macros")]

use growler::{GrowlType, Limits, Schema};

mod shop {
    use growler::GrowlType;

    #[derive(GrowlType)]
    pub struct Item {
        pub sku: String,
    }
}

mod warehouse {
    use growler::GrowlType;

    #[derive(GrowlType)]
    pub struct Item {
        pub shelf: i64,
    }
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[growler::object(root)]
impl Root {
    async fn item(&self) -> shop::Item {
        shop::Item { sku: "a".into() }
    }

    async fn stock(&self) -> warehouse::Item {
        warehouse::Item { shelf: 1 }
    }
}

#[test]
fn two_types_with_one_schema_name_fail_at_startup() {
    let error = Schema::registered(&Limits::new()).unwrap_err().to_string();
    assert!(
        error.contains("schema type `Item` is declared by both"),
        "{error}"
    );
    assert!(error.contains("shop::Item"), "{error}");
    assert!(error.contains("warehouse::Item"), "{error}");
    assert!(error.contains("#[growl(name"), "{error}");
    // The text form fails the same way: there is no schema text to show.
    let source = growler::Schema::registered_source()
        .unwrap_err()
        .to_string();
    assert_eq!(source, error);
}
