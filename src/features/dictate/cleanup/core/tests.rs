use super::*;
fn synthetic(raw: &str) -> Vec<Word> {
    raw.split_whitespace()
        .map(|s| Word {
            text: s.into(),
            start: 0.,
            end: 0.,
        })
        .collect()
}
#[test]
fn boundaries() {
    for (gap, n) in [(0.499, 1), (0.500, 2), (0.501, 2)] {
        let mut words = synthetic("first next");
        words[1].start = gap;
        words[1].end = gap;
        assert_eq!(segment(&words).len(), n);
    }
    for n in [24, 25, 26] {
        let words = vec![synthetic("test").remove(0); n];
        assert_eq!(segment(&words)[0].len(), n.min(25));
        assert_eq!(segment(&words).len(), n.div_ceil(25));
    }
    let mut words = synthetic("um time overlaps");
    words[0].end = 0.3;
    let out = clean("um time overlaps", &words, &[], |r| {
        assert_eq!(r.gaps, [0., -0.3, 0.]);
        Some(vec![[0.; 2]; 3])
    });
    assert_eq!(out.text, "Time overlaps");
}
#[test]
fn decisions_and_seams() {
    for (raw, candidates, expected) in [
        ("we tried we tried again", &[0, 1][..], "We tried again"),
        ("I I found it", &[], "I found it"),
        (
            "She was like, “wait here.”",
            &[2],
            "She was like, “wait here.”",
        ),
        (
            "It costs like, 42 dollars",
            &[2],
            "It costs like, 42 dollars",
        ),
        ("Like, try again", &[0], "Try again"),
        ("Um, “please wait.”", &[], "“Please wait.”"),
        ("I tried, um. we left", &[], "I tried. We left"),
        ("I tried, um, and we left", &[], "I tried, and we left"),
        ("Well, um, fine", &[], "Well fine"),
        ("it is over, uh!", &[], "it is over!"),
        ("um um um done", &[], "Um um done"),
        ("Go now um wait", &[0], "Go now wait"),
        ("we will not- change it", &[2], "we will not- change it"),
        ("do not delete- this", &[2], "do not delete- this"),
        ("visit https://a.b- next", &[1], "visit https://a.b- next"),
        ("ask MacOS- tomorrow", &[1], "ask MacOS- tomorrow"),
        ("save 42- today", &[1], "save 42- today"),
        ("first Um Lane here", &[], "first Um Lane here"),
        ("say “um” here", &[1], "say “um” here"),
        ("hello there now", &[], "hello there now"),
    ] {
        let words = synthetic(raw);
        let out = clean(raw, &words, &["Um Lane".into()], |r| {
            Some(
                (0..r.gaps.len())
                    .map(|j| [if candidates.contains(&j) { DELETE } else { 0. }, 1.])
                    .collect(),
            )
        });
        assert!(!out.fallback);
        assert_eq!(out.text, expected, "{raw}");
    }
}
#[test]
fn failed_later_window_discards_every_edit() {
    let raw = "Um try this now try again";
    let mut words = synthetic(raw);
    words[3].start = 1.;
    words[3].end = 1.;
    for bad in [
        None,
        Some(vec![]),
        Some(vec![[1.1, 0.]; 3]),
        Some(vec![[0., f64::NAN]; 3]),
    ] {
        let out = clean(raw, &words, &[], |r| {
            if r.unit == 0 {
                Some(vec![[0.; 2]; 3])
            } else {
                bad.clone()
            }
        });
        assert_eq!(
            out,
            Output {
                text: raw.into(),
                kept: (0..6).collect(),
                fallback: true
            }
        );
    }
    assert!(clean("different", &words, &[], |_| unreachable!()).fallback);
    words[1].start = -1.;
    assert!(clean(raw, &words, &[], |_| unreachable!()).fallback);
}

#[test]
fn cuts_and_dictionary_across_units() {
    for (raw, expected) in [
        ("Try this, um uh, then leave", "Try this then leave"),
        ("Try this Um Lane right here", "Try this Um Lane right here"),
    ] {
        let mut words = synthetic(raw);
        for word in &mut words[3..] {
            word.start = 1.;
            word.end = 1.;
        }
        let out = clean(raw, &words, &["Um Lane".into()], |r| {
            Some(vec![[0.; 2]; r.gaps.len()])
        });
        assert_eq!(out.text, expected);
        assert!(!out.fallback);
    }
}

#[test]
fn frozen_seams() {
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!("seams.json")).unwrap();
    for case in cases {
        let words: Vec<_> = case["units"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|u| u.as_str().unwrap().split_whitespace())
            .collect();
        let keys: Vec<_> = words.iter().map(|w| guard::key(w)).collect();
        let cut: Vec<usize> = serde_json::from_value(case["cut"].clone()).unwrap();
        let deleted: Vec<_> = (0..words.len()).map(|i| cut.contains(&i)).collect();
        let (text, kept) = render::render(&words, &keys, &deleted).unwrap();
        assert_eq!(text, case["expected"]);
        assert_eq!(
            kept,
            (0..words.len())
                .filter(|i| !cut.contains(i))
                .collect::<Vec<_>>()
        );
    }
}
