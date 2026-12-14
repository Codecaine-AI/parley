//! Offline private-fixture verification. Output contains only counts, indices and timing.
mod core;
mod worker;
use core::{DELETE, Word};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
fn input(t: &Value) -> (String, Vec<Word>) {
    let words: Vec<_> = t["words"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| Word {
            text: w["text"].as_str().unwrap().into(),
            start: w["start"].as_f64().unwrap(),
            end: w["end"].as_f64().unwrap(),
        })
        .collect();
    (
        words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        words,
    )
}
fn stats(values: &mut [f64]) -> Value {
    values.sort_by(f64::total_cmp);
    let q = |p: f64| {
        let at = p * (values.len() - 1) as f64;
        values[at.floor() as usize]
            + (values[at.ceil() as usize] - values[at.floor() as usize]) * at.fract()
    };
    json!({"n":values.len(),"p50_ms":q(0.5),"p95_ms":q(0.95),"max_ms":q(1.0),"within_100ms":values.iter().filter(|&&v|v<=100.).count(),"within_240ms":values.iter().filter(|&&v|v<=240.).count(),"within_250ms":values.iter().filter(|&&v|v<=250.).count()})
}
fn report(value: Value) {
    println!("{value}");
    // The memory sampler acknowledges each phase after observing an idle worker.
    if std::env::var_os("PARLEY_REPLAY_MEMORY").is_some() {
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|s| s == "--check-assets") {
        let valid = worker::Assets::bundled(&PathBuf::from(&args[2]), &args[3]).is_some();
        report(json!({"assets_valid":valid}));
        std::process::exit(if valid { 0 } else { 1 });
    }
    let root = PathBuf::from(&args[1]);
    let contents = PathBuf::from(&args[2]);
    let pin = &args[3];
    let start = Instant::now();
    let assets = worker::Assets::bundled(&contents, pin).expect("artifact validation failed");
    let verified = start.elapsed().as_secs_f64() * 1000.;
    let now = Instant::now();
    let pool = worker::Pool::start(&assets, now + Duration::from_secs(30))
        .expect("worker cold start failed");
    report(
        json!({"workers":1,"artifact_verification_ms":verified,"cold_start_ms":now.elapsed().as_secs_f64()*1000.}),
    );
    let mut test_takes = vec![];
    for split in ["dev", "assess2"] {
        let data: Value =
            serde_json::from_slice(&std::fs::read(root.join(format!("{split}.json"))).unwrap())
                .unwrap();
        let terms: Vec<String> = serde_json::from_value(data["terms"].clone()).unwrap();
        let rows = data["data"].as_array().unwrap();
        let mut same = 0;
        let mut injected = 0;
        let mut segments = vec![];
        let mut takes = vec![];
        let mut differences = vec![];
        let mut crossings = vec![];
        let mut fallback = 0;
        for (idx, t) in rows.iter().enumerate() {
            let (raw, words) = input(t);
            let expected: Vec<usize> = serde_json::from_value(t["kept"].clone()).unwrap();
            let expected_text = t["text"].as_str().unwrap();
            let injected_out = core::clean(&raw, &words, &terms, |r| {
                Some(
                    t["scores"].as_array().unwrap()[r.offset..r.offset + r.gaps.len()]
                        .iter()
                        .map(|v| [v.as_f64().unwrap(), 0.])
                        .collect(),
                )
            });
            if !injected_out.fallback
                && injected_out.kept == expected
                && injected_out.text == expected_text
            {
                injected += 1;
            }
            let start = Instant::now();
            let requests = worker::requests(&words, &format!("{split}-{idx}"));
            let offsets: Vec<_> = requests.iter().map(|r| r.offset).collect();
            let (scores, _) = pool
                .score(requests, start + Duration::from_secs(10))
                .expect("scoring failure");
            let out = core::clean(&raw, &words, &terms, |r| scores.get(r.unit).cloned());
            takes.push(start.elapsed().as_secs_f64() * 1000.);
            // Independent single-window round trips, without take queueing.
            if split == "assess2" {
                for req in worker::requests(&words, "segment") {
                    let at = Instant::now();
                    let _ = pool
                        .score(vec![req], at + Duration::from_secs(10))
                        .expect("segment scoring failed");
                    segments.push(at.elapsed().as_secs_f64() * 1000.);
                }
            }
            fallback += usize::from(out.fallback);
            if !out.fallback && out.kept == expected && out.text == expected_text {
                same += 1;
            } else {
                differences.push(idx);
            }
            for (unit, score) in scores.iter().enumerate() {
                for (i, s) in score.iter().enumerate() {
                    let word = offsets[unit] + i;
                    let reference = t["scores"][word].as_f64().unwrap();
                    if (s[0] >= DELETE) != (reference >= DELETE) {
                        crossings.push(json!({"take_index":idx,"word_index":word,"reference_distance":reference-DELETE,"mac_distance":s[0]-DELETE}));
                    }
                }
            }
            if split == "assess2" {
                test_takes.push(words);
            }
        }
        report(
            json!({"split":split,"takes":rows.len(),"injected_parity":injected,"mac_parity":same,"fallbacks":fallback,"different_take_indices":differences,"threshold_crossings":crossings,"segments":if segments.is_empty(){Value::Null}else{stats(&mut segments)},"whole_takes":stats(&mut takes)}),
        );
    }
    // Joining whole fixture takes preserves their timing and inserts a 0.6s seam gap.
    // Run 30 different joins at each duration; no score or text leaves this process.
    for seconds in [60., 120., 300., 600.] {
        let mut times = vec![];

        let mut units = vec![];
        let mut fallback = 0;
        let mut deadline_fallback = 0;
        for run in 0..30 {
            let mut words = vec![];
            let mut at = 0.;
            let mut j = run;
            while at < seconds {
                let take = &test_takes[j % test_takes.len()];
                let shift = at - take[0].start;
                for word in take {
                    words.push(Word {
                        text: word.text.clone(),
                        start: word.start + shift,
                        end: word.end + shift,
                    });
                }
                at = words.last().unwrap().end + 0.6;
                j += 1;
            }
            // Trim to the requested audio duration so started-minute limits are exact.
            words.retain(|w| w.end <= seconds);
            let raw = words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let start = Instant::now();
            let req = worker::requests(&words, &format!("long-{run}"));
            units.push(req.len());
            let (scores, _) = pool
                .score(req, start + Duration::from_secs(10))
                .expect("long scoring failed");
            let out = core::clean(&raw, &words, &[], |r| scores.get(r.unit).cloned());
            fallback += usize::from(out.fallback);
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            let limit_ms = (150. + 50. * (seconds / 60.).ceil()).min(1000.);
            deadline_fallback += usize::from(out.fallback || elapsed >= limit_ms);
            times.push(elapsed);
        }
        report(
            json!({"synthetic_minutes":seconds/60.,"takes":30,"limit_ms":(150. + 50. * (seconds / 60.).ceil()).min(1000.),"raw_under_new_limit":deadline_fallback,"units_min":units.iter().min(),"units_max":units.iter().max(),"fallbacks":fallback,"whole_takes":stats(&mut times)}),
        );
    }
}
