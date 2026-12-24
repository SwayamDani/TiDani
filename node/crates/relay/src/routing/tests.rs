#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use super::*;
use crate::frames::from_value;
use crate::testing::shared_json;
use serde_json::json;

const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

fn filter(m: u32, k: u8) -> BloomFilterFrame {
    let mut bloom = swarm_tokenizer::Bloom::with_params(m, k);
    bloom.insert(b"key", "term");
    BloomFilterFrame::from_bloom(&bloom, "k1", 2)
}

fn band(lo: &str, hi: &str) -> Value {
    json!({"lo": lo, "hi": hi, "centroids": [{"c": "AAAAAA", "n": 20}]})
}

fn profile(bands: Vec<Value>) -> Value {
    json!({"v": 3, "type": "node_profile", "model": "m", "dimension": 4, "bands": bands})
}

fn judge(frame: Value) -> Result<NodeProfileV3, FrameError> {
    from_value::<NodeProfileV3>(frame)
}

fn with(frame: &Value, path: &[&str], value: Value) -> Value {
    let mut out = frame.clone();
    let mut at = &mut out;
    for p in path {
        at = match p.parse::<usize>() {
            Ok(i) => &mut at[i],
            Err(_) => &mut at[*p],
        };
    }
    *at = value;
    out
}

#[test]
fn a_routing_key_is_checked_and_decoded() {
    let ok = json!({"type": "routing_key", "key_id": "k-1_A", "key": KEY, "profile_version": 3});
    let key = from_value::<RoutingKey>(ok.clone()).unwrap();
    assert_eq!(key.key_bytes()[..4], [0, 1, 2, 3]);
    assert_eq!(key.config().key_id, "k-1_A");
    assert!(from_value::<RoutingKey>(with(&ok, &["profile_version"], json!(7.0))).is_ok());
    for bad in [
        with(&ok, &["key_id"], json!("")),
        with(&ok, &["key_id"], json!("a".repeat(65))),
        with(&ok, &["key_id"], json!("a.b")),
        with(&ok, &["key"], json!(&KEY[..42])),
        with(&ok, &["key"], json!(format!("{KEY}A"))),
        with(&ok, &["key"], json!(KEY.replace('A', "+"))),
        with(&ok, &["profile_version"], json!(2)),
        with(&ok, &["profile_version"], json!("3")),
        with(&ok, &["v"], json!(3)),
        with(&ok, &["extra"], json!(1)),
    ] {
        assert!(from_value::<RoutingKey>(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn the_key_never_shows_in_debug() {
    let key = from_value::<RoutingKey>(json!({"key_id": "k", "key": KEY, "profile_version": 3})).unwrap();
    assert!(!format!("{key:?}").contains(KEY));
    assert!(!format!("{:?}", key.config()).contains("[0, 1, 2"));
}

#[test]
fn v3_frames_fill_their_defaults_and_refuse_other_versions() {
    let p = judge(json!({"model": "m", "dimension": 4, "bands": []})).unwrap();
    assert_eq!(
        serde_json::to_value(&p).unwrap(),
        json!({"v": 3, "type": "node_profile", "model": "m", "dimension": 4, "bands": []})
    );
    for v in [json!(2), json!(4), json!("3"), json!(null)] {
        assert!(judge(with(&profile(vec![]), &["v"], v)).is_err());
    }
    assert!(judge(with(&profile(vec![]), &["type"], json!("node_stats"))).is_err());
}

#[test]
fn profile_checks() {
    let one = profile(vec![band("A", "B")]);
    assert!(judge(one.clone()).is_ok());
    let bad = |frame: Value| assert!(judge(frame.clone()).is_err(), "{frame}");
    // model and dimension
    bad(with(&one, &["model"], json!("")));
    bad(with(&one, &["model"], json!("x".repeat(201))));
    assert!(judge(with(&one, &["model"], json!("x".repeat(200)))).is_ok());
    bad(with(&one, &["dimension"], json!(0)));
    bad(with(&one, &["dimension"], json!(1025)));
    bad(with(&one, &["dimension"], json!(8))); // centroid length is for dimension 4
                                               // centroids
    bad(with(&one, &["bands", "0", "centroids", "0", "n"], json!(19)));
    bad(with(&one, &["bands", "0", "centroids", "0", "c"], json!("AAAAA")));
    bad(with(&one, &["bands", "0", "centroids", "0", "c"], json!("AAAA+A")));
    bad(with(&one, &["bands", "0", "centroids", "0", "c"], json!("AAAAA=")));
    bad(with(&one, &["bands", "0", "centroids", "0", "x"], json!(1)));
    let many = |n: usize| with(&one, &["bands", "0", "centroids"], json!(vec![json!({"c": "AAAAAA", "n": 20}); n]));
    assert!(judge(many(16)).is_ok());
    bad(many(17));
    // a band must say something
    bad(with(&one, &["bands", "0", "centroids"], json!([])));
    // bands
    assert!(judge(profile(vec![band("A", "B"), band("C", "D")])).is_ok());
    bad(profile(vec![band("A", "C"), band("B", "D")]));
    bad(profile(vec![band("A", "B"), band("B", "D")]));
    bad(profile(vec![band("C", "D"), band("A", "B")]));
    bad(profile(vec![band("C", "B")]));
    let names = ["A", "B", "C", "D", "E", "F", "G", "H", "I"];
    assert!(judge(profile(names[..8].iter().map(|n| band(n, n)).collect())).is_ok());
    bad(profile(names.iter().map(|n| band(n, n)).collect()));
}

#[test]
fn filter_checks() {
    let with_terms = |f: &BloomFilterFrame| {
        let mut v = profile(vec![band("A", "B")]);
        v["bands"][0]["terms"] = serde_json::to_value(f).unwrap();
        v
    };
    let with_names = |f: &BloomFilterFrame| {
        let mut v = profile(vec![band("A", "B")]);
        v["bands"][0]["names"] = serde_json::to_value(f).unwrap();
        v
    };
    assert!(judge(with_terms(&filter(64, 1))).is_ok());
    assert!(judge(with_terms(&filter(262_144, 32))).is_ok());
    assert!(judge(with_terms(&filter(100, 7))).is_ok(), "m need not be a multiple of 8");
    assert!(judge(with_names(&filter(65_536, 4))).is_ok());
    assert!(judge(with_names(&filter(65_537, 4))).is_err(), "names cap");
    assert!(judge(with_terms(&filter(262_145, 4))).is_err(), "terms cap");
    assert!(judge(with_terms(&filter(63, 4))).is_err(), "minimum");
    // a filter alone makes a band
    let mut only = profile(vec![band("A", "B")]);
    only["bands"][0]["centroids"] = json!([]);
    only["bands"][0]["terms"] = serde_json::to_value(filter(64, 3)).unwrap();
    assert!(judge(only).is_ok());

    let good = filter(128, 3);
    let bad = |f: BloomFilterFrame| assert!(f.check(MAX_TERM_FILTER_BITS).is_err(), "{f:?}");
    assert!(good.check(MAX_TERM_FILTER_BITS).is_ok());
    bad(BloomFilterFrame { key_id: "a.b".into(), ..good.clone() });
    bad(BloomFilterFrame { key_id: String::new(), ..good.clone() });
    bad(BloomFilterFrame { tokenizer_version: 0, ..good.clone() });
    bad(BloomFilterFrame { k: 0, ..good.clone() });
    bad(BloomFilterFrame { k: 33, ..good.clone() });
    bad(BloomFilterFrame { k: 4, ..good.clone() }); // header says 3
    bad(BloomFilterFrame { m: 127, ..good.clone() });
    bad(BloomFilterFrame { bits: format!("{}=", good.bits), ..good.clone() });
    bad(BloomFilterFrame { bits: format!("{}A", good.bits), ..good.clone() });
    bad(BloomFilterFrame { bits: good.bits[..good.bits.len() - 4].into(), ..good.clone() });
    bad(BloomFilterFrame { bits: "+/".into(), ..good.clone() });
    // the format byte
    let mut bytes = URL_SAFE_NO_PAD.decode(&good.bits).unwrap();
    bytes[0] = 2;
    bad(BloomFilterFrame { bits: URL_SAFE_NO_PAD.encode(&bytes), ..good.clone() });
    // the header's m
    bytes[0] = 1;
    bytes[2] = 129;
    bad(BloomFilterFrame { bits: URL_SAFE_NO_PAD.encode(&bytes), ..good });
}

#[test]
fn from_bloom_round_trips() {
    let mut bloom = swarm_tokenizer::Bloom::with_params(512, 5);
    let key = swarm_tokenizer::filter_key(&[7; 32], swarm_tokenizer::FilterKind::Terms, "A", "B");
    bloom.insert_hash(&swarm_tokenizer::keyed_hash(&key, "inv-1"));
    let f = BloomFilterFrame::from_bloom(&bloom, "k", swarm_tokenizer::TOKENIZER_VERSION);
    assert_eq!((f.m, f.k, f.tokenizer_version), (512, 5, 2));
    f.check(MAX_TERM_FILTER_BITS).unwrap();
    let back = swarm_tokenizer::Bloom::from_bytes(&URL_SAFE_NO_PAD.decode(&f.bits).unwrap()).unwrap();
    assert_eq!(back, bloom);
}

#[test]
fn profile_frame_dispatch() {
    let empty3 = ProfileFrame::empty(3, "m".into(), 4);
    assert_eq!(serde_json::from_str::<Value>(&empty3.to_json().unwrap()).unwrap(), profile(vec![]));
    empty3.check().unwrap();
    let empty2 = ProfileFrame::empty(2, "m".into(), 4);
    assert!(matches!(empty2, ProfileFrame::V2(_)));
    assert_eq!(
        serde_json::from_str::<Value>(&empty2.to_json().unwrap()).unwrap(),
        json!({"v": 2, "type": "node_profile", "model": "m", "dimension": 4, "bands": []})
    );
    assert!(ProfileFrame::empty(3, String::new(), 4).check().is_err());
    assert!(ProfileFrame::empty(2, "m".into(), 0).check().is_err());
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

#[test]
fn every_routing_vector_is_judged_as_the_contract_judges_it() {
    let v = shared_json("vectors/routing.json");
    let mut seen = 0;
    for case in v["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let frame = case["frame"].clone();
        let outcome = match case["schema"].as_str().unwrap() {
            "node-routing-v3/node_profile_v3" => judge(frame).map(|f| serde_json::to_value(f).unwrap()),
            "node-routing-v3/routing_key" => from_value::<RoutingKey>(frame).map(|f| serde_json::to_value(f).unwrap()),
            _ => continue,
        };
        seen += 1;
        if case["valid"].as_bool().unwrap() {
            assert_eq!(outcome.unwrap_or_else(|e| panic!("{name}: {e}")), case["parsed"], "{name}");
        } else {
            assert!(outcome.is_err(), "{name} should be refused");
        }
    }
    assert!(seen >= 25, "only {seen} routing vectors");
}

#[test]
fn filter_keys_and_filters_match_the_vectors() {
    use swarm_tokenizer::{filter_key, keyed_hash, Bloom, FilterKind};
    let v = shared_json("vectors/routing.json");
    for case in v["filter_keys"].as_array().unwrap() {
        let kind = FilterKind::parse(case["kind"].as_str().unwrap()).unwrap();
        let key = filter_key(
            &hex(case["routing_key_hex"].as_str().unwrap()),
            kind,
            case["lo"].as_str().unwrap(),
            case["hi"].as_str().unwrap(),
        );
        let got: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, case["filter_key_hex"].as_str().unwrap(), "{case}");
    }
    for case in v["filters"].as_array().unwrap() {
        let kind = FilterKind::parse(case["kind"].as_str().unwrap()).unwrap();
        let key = filter_key(
            &hex(case["routing_key_hex"].as_str().unwrap()),
            kind,
            case["lo"].as_str().unwrap(),
            case["hi"].as_str().unwrap(),
        );
        let mut bloom = Bloom::with_params(case["m"].as_u64().unwrap() as u32, case["k"].as_u64().unwrap() as u8);
        for t in case["terms"].as_array().unwrap() {
            bloom.insert_hash(&keyed_hash(&key, t.as_str().unwrap()));
        }
        assert_eq!(URL_SAFE_NO_PAD.encode(bloom.to_bytes()), case["bits"].as_str().unwrap(), "{case}");
        for t in case["absent"].as_array().unwrap() {
            assert!(!bloom.contains_hash(&keyed_hash(&key, t.as_str().unwrap())), "{t}");
        }
    }
}
