//! Identity of a request and of a `@mutate` call, for the idempotency store.

use sha2::{Digest, Sha256};

use crate::wire::{selection::plan::Write, Value};

use crate::exec::call::Parent;

/// SHA-256 over the canonical form of a selection. Reordering keys,
/// arguments, or `$on` branches does not change it.
pub(crate) fn fingerprint(selection: &Value) -> String {
    hex(&Sha256::digest(selection.encode()))
}

/// Two aliases are two calls even if the method and arguments are identical.
/// The checked path distinguishes them without depending on list positions.
pub(crate) fn effect_id(parent: &Parent, method: &str, write: &Write) -> Option<String> {
    let parent = match parent {
        Parent::Root => Value::Null,
        Parent::Scope(ty) => Value::Text(ty.clone()),
        // An object without a key has no identity a return could be filed under.
        Parent::Entity { ty, key } => Value::Array(vec![
            Value::Text(ty.clone()),
            key.as_ref()?.value().canonical(),
        ]),
    };
    Some(fingerprint(&Value::Array(vec![
        parent,
        Value::Text(method.into()),
        Value::Text(write.path.clone()),
        Value::Map(write.sent.clone()),
    ])))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_id_separates_types_and_values() {
        let call = |value| Write {
            path: "a".into(),
            sent: vec![("n".to_owned(), value)],
        };
        let args = call(Value::Int(1));
        let text = call(Value::Text("1".into()));
        assert_ne!(
            effect_id(&Parent::Root, "add", &args),
            effect_id(&Parent::Root, "add", &text)
        );
        assert_ne!(
            effect_id(&Parent::Root, "write", &args),
            effect_id(&Parent::Scope("root".into()), "write", &args)
        );
        let keyless = Parent::Entity {
            ty: "Pet".into(),
            key: None,
        };
        assert_eq!(effect_id(&keyless, "write", &args), None);
    }
}
