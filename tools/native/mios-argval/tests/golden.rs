// AI-hint: Byte-for-byte golden of the Python reject messages (captured from mios_argval.py before the port) plus a proptest differential against a literal reference model.
// AI-related: tests/golden-cases.json, tests/golden-messages.json, usr/lib/mios/agent-pipe/mios_argval.py
use mios_argval_native::validate_enum_args;
use proptest::prelude::*;
use serde_json::{json, Value};

#[test]
fn reject_messages_match_python_golden() {
    let g: Value = serde_json::from_str(include_str!("golden-cases.json")).unwrap();
    let want: Vec<Value> = serde_json::from_str(include_str!("golden-messages.json")).unwrap();
    for (c, w) in g["cases"].as_array().unwrap().iter().zip(want) {
        let got = validate_enum_args(
            &g["catalog"],
            &g["synonyms"],
            c["tool"].as_str().unwrap(),
            &c["args"],
        );
        assert_eq!(got.map(Value::String).unwrap_or(Value::Null), w, "case {c}");
    }
}

proptest! {
    // Differential over random catalogs: the reference model is the Python body restated for string args.
    #[test]
    fn matches_reference_model(
        enum_ in proptest::collection::vec("[a-z']{1,5}", 1..4),
        val in "[a-z' ]{0,6}",
        via_alias in any::<bool>(),
    ) {
        let catalog = json!({"t": {"params": {"a": {"enum": enum_}}}});
        let syn = json!({"t": {"a": ["al"]}});
        let key = if via_alias { "al" } else { "a" };
        let args = json!({ key: val });
        let got = validate_enum_args(&catalog, &syn, "t", &args);
        let expect_reject = !val.trim().is_empty() && !enum_.contains(&val);
        prop_assert_eq!(got.is_some(), expect_reject);
        if let Some(m) = got {
            prop_assert!(m.starts_with("verb 't' arg 'a'="));
            prop_assert!(m.ends_with("."));
        }
    }
}
