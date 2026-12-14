use super::*;
use serde_json::{Value, json};

#[test]
fn rejects_invalid_requests() {
    let req = json!({"version":1,"take":"x","unit":0,"words":["a","b"],"start":0,"count":2,"offset":0,"gaps":[0,0.1]});
    for (field, value) in [
        ("version", json!(2)),
        ("take", json!("")),
        ("extra", json!(0)),
        ("offset", json!(1)),
        ("unit", json!(1)),
        ("start", json!(usize::MAX)),
        ("count", json!(0)),
        ("gaps", json!([0])),
        ("gaps", json!([0, 0.5])),
        ("words", json!(["a", ""])),
    ] {
        let mut bad = req.clone();
        bad[field] = value;
        assert!(!serde_json::from_value::<Request>(bad).is_ok_and(|r| r.validate().is_ok()));
    }
}

#[test]
#[ignore = "private fixtures"]
fn tensors() {
    let root = PathBuf::from(std::env::var_os("CLEANUP_ROOT").unwrap());
    let tok = Tokenizer::from_file(root.join("export/tokenizer.json")).unwrap();
    for split in ["dev", "assess2"] {
        let data: Value = serde_json::from_slice(
            &std::fs::read(root.join(format!("fixtures/{split}.json"))).unwrap(),
        )
        .unwrap();
        let mut n = 0;
        for t in data["data"].as_array().unwrap() {
            for (unit, u) in t["units"].as_array().unwrap().iter().enumerate() {
                let index = |field: &str| u[field].as_u64().unwrap() as usize;
                let window = index("offset") - index("start")..index("window_end");
                let r = Request {
                    version: 1,
                    take: "x".into(),
                    unit,
                    words: t["words"].as_array().unwrap()[window]
                        .iter()
                        .map(|w| w["text"].as_str().unwrap().to_owned())
                        .collect(),
                    offset: index("offset"),
                    start: index("start"),
                    count: index("count"),
                    gaps: serde_json::from_value(u["gaps"].clone()).unwrap(),
                };
                let parts = chunks(&tok, &r).unwrap();
                let reference = u["chunks"].as_array().unwrap();
                assert_eq!(parts.len(), reference.len());
                for (part, c) in parts.iter().zip(reference) {
                    assert!(json!(part.ids) == c["ids"]);
                    assert_eq!(json!(part.positions), c["positions"]);
                    let rows: Vec<[f32; 14]> =
                        serde_json::from_value(c["features"].clone()).unwrap();
                    assert_eq!(part.features, rows.as_flattened());
                }
                n += 1;
            }
        }
        println!("{split} {n} units matched");
    }
}

#[test]
#[ignore = "private tokenizer"]
fn whole_word_chunks() {
    let root = PathBuf::from(std::env::var_os("CLEANUP_ROOT").unwrap());
    let tok = Tokenizer::from_file(root.join("export/tokenizer.json")).unwrap();
    let mut r = Request {
        version: 1,
        take: "x".into(),
        unit: 0,
        words: vec!["!".repeat(510), "and".into(), "then".into()],
        offset: 0,
        start: 0,
        count: 3,
        gaps: vec![0.; 3],
    };
    let parts = chunks(&tok, &r).unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].ids.len(), 512);
    assert_eq!(parts[1].positions, [1, 2]);
    assert_eq!(parts[1].features[13], 1.);
    r.words[0].push('!');
    assert!(chunks(&tok, &r).is_err());
}
