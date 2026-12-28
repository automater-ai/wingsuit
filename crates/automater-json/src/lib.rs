//! Zero-dependency RFC 8259 JSON parser, serializer, `Value` DOM, and derive macros.

extern crate self as automater_json;

pub mod de;
pub mod error;
pub mod macros;
pub mod ser;
pub mod value;

pub use automater_json_derive::{JsonDeserialize, JsonSerialize};
pub use de::{
    from_reader, from_slice, from_str, parse_str, Deserializer, IgnoredAny, JsonDeserialize,
    StreamDeserializer,
};
pub use error::{Error, ErrorKind, Result};
pub use ser::{
    to_string, to_string_pretty, to_vec, to_vec_pretty, to_writer, to_writer_pretty, JsonSerialize,
};
pub use value::{from_value, from_value_ref, to_value, Map, Number, Value, ValueIndex};

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(rename_all = "camelCase")]
    struct SampleConfig {
        user_name: String,
        #[json(default)]
        retry_count: u32,
        #[json(rename = "type")]
        kind: String,
        #[json(skip_serializing_if = "Option::is_none", default)]
        note: Option<String>,
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(tag = "kind", content = "payload", rename_all = "snake_case")]
    enum AdjacentlyTagged {
        Ping,
        Echo(String),
        Stats { ok_count: u64 },
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(tag = "type")]
    enum InternallyTagged {
        Ready,
        Message { text: String },
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(untagged)]
    enum Untagged {
        Num(i64),
        Text(String),
    }

    #[test]
    fn roundtrip_structs_and_enums() {
        let cfg = SampleConfig {
            user_name: "alice".into(),
            retry_count: 3,
            kind: "worker".into(),
            note: None,
        };
        let s = to_string(&cfg).unwrap();
        assert_eq!(
            s,
            r#"{"userName":"alice","retryCount":3,"type":"worker"}"#
        );
        let parsed: SampleConfig = from_str(&s).unwrap();
        assert_eq!(parsed, cfg);

        let min: SampleConfig = from_str(r#"{"userName":"bob","type":"edge"}"#).unwrap();
        assert_eq!(min.retry_count, 0);
        assert_eq!(min.note, None);

        for ev in [
            AdjacentlyTagged::Ping,
            AdjacentlyTagged::Echo("hi".into()),
            AdjacentlyTagged::Stats { ok_count: 7 },
        ] {
            let js = to_string(&ev).unwrap();
            let back: AdjacentlyTagged = from_str(&js).unwrap();
            assert_eq!(back, ev);
        }

        let it = InternallyTagged::Message { text: "hello".into() };
        let it_s = to_string(&it).unwrap();
        assert_eq!(it_s, r#"{"type":"Message","text":"hello"}"#);
        assert_eq!(from_str::<InternallyTagged>(&it_s).unwrap(), it);

        assert_eq!(from_str::<Untagged>("42").unwrap(), Untagged::Num(42));
        assert_eq!(
            from_str::<Untagged>("\"ok\"").unwrap(),
            Untagged::Text("ok".into())
        );
    }

    #[test]
    fn surrogate_pairs_and_escapes() {
        let v: Value = from_str(r#"{"emoji":"\uD83D\uDE80","ctrl":"\b\f\n\r\t\"\\\/"}"#).unwrap();
        assert_eq!(v["emoji"].as_str(), Some("🚀"));
        assert_eq!(v["ctrl"].as_str(), Some("\x08\x0c\n\r\t\"\\/"));
        assert!(from_str::<Value>(r#""\uD800""#).is_err());
        assert!(from_str::<Value>(r#""\uDC00""#).is_err());
    }

    #[test]
    fn json_macro_and_pointer() {
        let name = "world";
        let v = json!({
            "hello": name,
            "nums": [1, 2, 3],
            "nested": { "flag": true, "empty": null }
        });
        assert_eq!(v.pointer("/nums/1").and_then(Value::as_i64), Some(2));
        assert_eq!(v["nested"]["flag"].as_bool(), Some(true));
        let pretty = to_string_pretty(&v).unwrap();
        assert!(pretty.contains('\n'));
        assert_eq!(from_str::<Value>(&pretty).unwrap(), v);
    }

    #[test]
    fn rejects_malformed_json_and_excessive_depth() {
        assert!(from_str::<Value>("").is_err());
        assert!(from_str::<Value>("01").is_err());
        assert!(from_str::<Value>("[1,]").is_err());
        assert!(from_str::<Value>("{\"a\":1} trailing").is_err());
        let deep = "[".repeat(600) + &"]".repeat(600);
        assert!(from_str::<Value>(&deep).is_err());
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    struct InnerFlat {
        inner_id: u32,
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(deny_unknown_fields)]
    struct OuterStrictFlatten {
        outer_id: u32,
        #[json(flatten)]
        inner: InnerFlat,
    }

    #[derive(Debug, PartialEq, JsonSerialize, JsonDeserialize)]
    #[json(tag = "kind", deny_unknown_fields)]
    enum StrictInternallyTagged {
        Ping,
        Data { count: u32 },
    }

    #[test]
    fn i128_u128_full_precision_and_deny_unknown_fields_with_flatten_and_unit_tag() {
        let min_i: i128 = i128::MIN;
        let max_i: i128 = i128::MAX;
        let max_u: u128 = u128::MAX;
        assert_eq!(from_str::<i128>(&to_string(&min_i).unwrap()).unwrap(), min_i);
        assert_eq!(from_str::<i128>(&to_string(&max_i).unwrap()).unwrap(), max_i);
        assert_eq!(from_str::<u128>(&to_string(&max_u).unwrap()).unwrap(), max_u);

        let valid = OuterStrictFlatten {
            outer_id: 1,
            inner: InnerFlat { inner_id: 2 },
        };
        let encoded = to_string(&valid).unwrap();
        assert_eq!(from_str::<OuterStrictFlatten>(&encoded).unwrap(), valid);
        assert!(from_str::<OuterStrictFlatten>(
            r#"{"outer_id":1,"inner_id":2,"sneaky":true}"#
        )
        .is_err());

        assert_eq!(
            from_str::<StrictInternallyTagged>(r#"{"kind":"Ping"}"#).unwrap(),
            StrictInternallyTagged::Ping
        );
        assert!(from_str::<StrictInternallyTagged>(r#"{"kind":"Ping","extra":1}"#).is_err());
        assert!(from_str::<StrictInternallyTagged>(r#"{"kind":"Data","count":1,"extra":2}"#).is_err());
    }
}
