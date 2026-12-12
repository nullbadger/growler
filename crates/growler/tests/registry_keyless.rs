//! An object that has resolvers but no key can never run them. That is a
//! startup error, not a `not resolvable` slot on the first request.

#![cfg(feature = "macros")]

use growler::{object, GrowlType, Limits, Schema};

#[derive(GrowlType)]
#[growl(object)]
struct Report {
    title: String,
}

#[object]
impl Report {
    #[growl(field)]
    async fn pages(&self) -> i64 {
        self.title.len() as i64
    }
}

#[derive(GrowlType)]
#[growl(object)]
struct Root;

#[object(root)]
impl Root {
    async fn report(&self) -> Report {
        Report { title: "q4".into() }
    }
}

#[test]
fn a_keyless_object_with_resolvers_fails_at_startup() {
    let error = Schema::registered(&Limits::new()).unwrap_err().to_string();
    assert!(error.contains("object `Report`"), "{error}");
    assert!(
        error.contains("has resolvers but no #[growl(key)] field"),
        "{error}"
    );
}
