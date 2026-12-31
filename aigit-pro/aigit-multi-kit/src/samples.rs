//! 和 TypeScript 版 `aigit-site` 对同一批现状单样例，见 `samples/README.md`。

use crate::manifest::{self, ParsedManifest};
use crate::refs;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

fn cases() -> Value {
    let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/samples/cases.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[test]
fn refs_match_the_samples() {
    let all = cases();
    for pair in list(&all["refs"]["remote_main"]) {
        assert_eq!(refs::remote_main_ref(text(&pair[0])), text(&pair[1]));
    }
    for pair in list(&all["refs"]["parse_machine"]) {
        assert_eq!(json!(refs::parse_machine_ref(text(&pair[0]))), pair[1]);
    }
}

#[test]
fn part_decoding_matches_the_samples() {
    let all = cases();
    for case in list(&all["parts"]["valid"]) {
        let mut out = Vec::new();
        for raw in list(&case["commits"]) {
            manifest::decode_part_into(text(raw).as_bytes(), &mut out).unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            text(&case["expected"]),
            "{}",
            case["about"]
        );
    }
    for case in list(&all["parts"]["invalid"]) {
        let mut out = Vec::new();
        assert!(
            manifest::decode_part_into(text(&case["commit"]).as_bytes(), &mut out).is_err(),
            "{}",
            case["about"]
        );
    }
}

#[test]
fn manifests_match_the_samples() {
    let all = cases();
    for case in list(&all["manifests"]["active"]) {
        let bytes = serde_json::to_vec(&case["json"]).unwrap();
        let offer = &case["versions_offer"];
        let parsed = manifest::parse(&bytes, |_| {
            assert!(!offer.is_null(), "{}", case["about"]);
            Ok(serde_json::to_vec(offer).unwrap())
        })
        .unwrap_or_else(|e| panic!("{}: {e:?}", case["about"]));
        let ParsedManifest::Active(m) = parsed else {
            panic!("expected Active for {}", case["about"]);
        };
        let exp = &case["expected"];
        let facts: Vec<&str> = m.facts.keys().map(String::as_str).collect();
        let change_latest: BTreeMap<&str, Option<&str>> = m
            .changes
            .iter()
            .map(|(k, v)| (k.as_str(), v.latest.as_deref()))
            .collect();
        assert_eq!(
            json!({
                "machine": m.machine,
                "name": m.name,
                "site": m.site,
                "written": m.written,
                "seq": m.seq,
                "branch": m.branch,
                "main": m.main,
                "drafts_paused": m.drafts_paused,
                "facts": facts,
                "change_latest": change_latest,
            }),
            *exp,
            "{}",
            case["about"]
        );
    }
    for case in list(&all["manifests"]["forgotten"]) {
        let bytes = serde_json::to_vec(&case["json"]).unwrap();
        let parsed = manifest::parse(&bytes, |_| unreachable!()).unwrap();
        let ParsedManifest::Forgotten(f) = parsed else {
            panic!("expected Forgotten for {}", case["about"]);
        };
        assert_eq!(
            json!({
                "machine": f.machine,
                "name": f.name,
                "written": f.written,
                "seq": f.seq,
            }),
            case["expected"],
            "{}",
            case["about"]
        );
    }
    for case in list(&all["manifests"]["unsupported"]) {
        let bytes = serde_json::to_vec(&case["json"]).unwrap();
        let parsed = manifest::parse(&bytes, |_| unreachable!()).unwrap();
        let ParsedManifest::UnsupportedFormat {
            format,
            machine,
            written,
            seq,
        } = parsed
        else {
            panic!("expected UnsupportedFormat for {}", case["about"]);
        };
        assert_eq!(
            json!({
                "format": format,
                "machine": machine,
                "written": written,
                "seq": seq,
            }),
            case["expected"],
            "{}",
            case["about"]
        );
    }
    for case in list(&all["manifests"]["invalid"]) {
        let raw = text(&case["raw"]).as_bytes();
        let offer = case["versions_offer_raw"].as_str().map(str::as_bytes);
        let res = manifest::parse(raw, |_| Ok(offer.unwrap_or_default().to_vec()));
        assert!(res.is_err(), "expected error for {}", case["about"]);
    }
}

#[test]
fn exchange_formats_match_go() {
    use crate::{notify, versions};
    let all: Value = serde_json::from_str(include_str!("../samples/exchange.json")).unwrap();
    fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(value: &Value) {
        let parsed = serde_json::from_value::<T>(value.clone()).unwrap();
        assert_eq!(json!(parsed), *value);
    }
    round_trip::<versions::Offer>(&all["offer"]);
    assert!(serde_json::from_value::<versions::Offer>(all["invalid_offer"].clone()).is_err());
    round_trip::<versions::TheirsResult>(&all["received"]);
    round_trip::<notify::Subscribe>(&all["subscribe"]);
    round_trip::<notify::Batch>(&all["batch"]);
    assert_eq!(all["subscribe"]["protocol"], notify::PROTOCOL);
    assert_eq!(all["batch"]["protocol"], notify::PROTOCOL);
    assert_eq!(
        refs::local_remote_version_ref("origin", &refs::pin_group("m1"), "v2"),
        all["staging"]
    );
}
