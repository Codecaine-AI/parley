const PROTECTED: &str = "zero oh one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty thirty forty fifty sixty seventy eighty ninety hundred thousand million billion trillion billionth halves quarters thirds fourths fifths sixths sevenths eighths ninths tenths dozen half quarter double triple twice percent all any both each every some more most less least many few several much enough none no not never neither nor without nothing nobody nowhere cannot unless if only except but until when whenever regardless pending while before after once provided assuming otherwise whether despite although though instead than also or and just even still always sometimes maybe perhaps likely unlikely probably possibly might may could would should must need about around approximately almost exactly roughly up down over under between per plus minus first second third fourth fifth sixth seventh eighth ninth tenth eleventh twelfth next last finally item bullet step number point part then that had very really so yes yeah nope please stop start run open close send save delete remove add keep set make put move copy paste cut edit write read create install undo redo merge deploy push pull git sudo bun npm cd rm ls curl echo python bash command terminal build execute launch restart switch drop chmod mkdir mv cp ssh docker enter press click";
use super::{DELETE, LIKE};
use std::ops::Range;

pub fn key(word: &str) -> String {
    word.to_lowercase()
        .trim_start_matches(['“', '"', '\'', '('])
        .trim_end_matches(['.', ',', '!', '?', ';', ':', '“', '”', '"', '\'', ')'])
        .replace('’', "'")
}
fn has(table: &str, k: &str) -> bool {
    table.split_ascii_whitespace().any(|w| w == k)
}
pub fn filler(k: &str) -> bool {
    matches!(k, "um" | "uh" | "uhm" | "er")
}
pub fn hesitation(k: &str) -> bool {
    filler(k) || matches!(k, "like" | "erm")
}
fn protected(w: &str, k: &str) -> bool {
    let b = w.as_bytes();
    b.iter()
        .any(|c| c.is_ascii_digit() || b"/\\~@#$%_*+=<>|`".contains(c))
        || w.starts_with('-')
        || b.windows(3)
            .any(|s| s[1] == b'.' && s[0].is_ascii_alphanumeric() && s[2].is_ascii_alphanumeric())
        || (b.len() == 2 && b[0].is_ascii_alphabetic() && matches!(b[1], b'.' | b')'))
        || k.split('-')
            .any(|p| p.ends_with("n't") || has(PROTECTED, p))
}
fn quantity(k: &str) -> bool {
    k.chars().any(|c| c.is_ascii_digit() || "$£€¥".contains(c))
        || has(
            "zero one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty thirty forty fifty sixty seventy eighty ninety hundred thousand million billion another couple few several dozen half quarter double midnight noon minute minutes second seconds hour hours day days week weeks month months year years dollar dollars cent cents",
            k.split('-').next().unwrap_or_default(),
        )
}
fn comparison(k: &str) -> bool {
    has(
        "i'm we're it's he's she's they're you're that's i'ma am is are was were be being been make makes made making build built create created set up like look looks feel feels sound sounds seem seems",
        k,
    )
}
fn protect_like(words: &[&str], keys: &[String], i: usize, score: f64) -> bool {
    let before = i.checked_sub(1).map_or("", |j| words[j]);
    let prior = i.checked_sub(1).map_or("", |j| keys[j].as_str());
    let terminal = before.ends_with(['.', '!', '?']);
    let left = if terminal { "" } else { prior };
    let next = keys.get(i + 1).map_or("", String::as_str);
    let amount = if has("a an the", next) {
        keys.get(i + 2).map_or("", String::as_str)
    } else {
        next
    };
    let comma = words[i].ends_with(',');
    if amount.is_empty()
        || quantity(amount)
        || has(
            "some many more less about around roughly almost over under maybe nearly approximately twice all both most much enough lot bit little bunch ton tons dozen dozens hundred hundreds thousand thousands million millions",
            amount,
        )
        || (!before.ends_with(',')
            && has(
                "just exactly more less much rather kinda kind sort i we they you he she really not",
                left,
            ))
        || (!left.is_empty() && has("that this those these them him her", next) && !comma)
        || (next == "how"
            && !left.is_empty()
            && !has("and or then of into out about that on for so", left))
        || has(
            "similar similarity same unlike act acts acted acting taste tastes smell smells work works worked working behave behaves behaved behaving thing things something anything nothing stuff felt looked seemed sounded looking feeling sounding seeming would i'd you'd we'd they'd he'd she'd example examples",
            left,
        )
        || comparison(left)
        || words[i + 1].starts_with(['"', '“', '‘', '\''])
    {
        return true;
    }
    if comma && score >= LIKE {
        return false;
    }
    (comma && (before.is_empty() || terminal || words[i] == "Like,"))
        || comparison(prior)
        || has(
            "i we you they he she i'd we'd you'd they'd he'd she'd would really look looks feel feels sound sounds seems not be just things something anything more kinda of",
            prior,
        )
        || has("it this that them him her to how", next)
}

pub struct Plan {
    pub deleted: Vec<bool>,
    #[cfg(test)]
    pub rules: Vec<usize>,
    #[cfg(test)]
    pub blocked: Vec<(usize, &'static str)>,
}

// The prefix is exactly one raw unit. The second prior unit is model-only.
pub fn plan(
    words: &[&str],
    keys: &[String],
    prefix: usize,
    dictionary: &[Vec<String>],
    scores: &[[f64; 2]],
) -> Option<Plan> {
    let n = scores.len();
    let mut protect = vec![false; keys.len()];
    for term in dictionary {
        for (j, part) in keys.windows(term.len()).enumerate() {
            if part == term {
                protect[j..j + term.len()].fill(true)
            }
        }
    }
    let mut rules = vec![false; n];
    let mut remaining = n * 2 / 5;
    for j in 0..n {
        let i = prefix + j;
        let w = words[i];
        let k = &keys[i];
        let b = w.as_bytes();
        let name = b.windows(2).enumerate().any(|(p, s)| {
            s[1].is_ascii_uppercase()
                && (s[0].is_ascii_lowercase() || (p == 0 && s[0].is_ascii_uppercase()))
        });
        let literal = w.contains(['"','“','”','‘','’','\''])
            || keys[i.saturating_sub(3)..(i+3).min(keys.len())]
                .iter()
                .any(|s|has(
                    "word words say says said typed write spell spelled sound literal literally called quote filler fillers remove delete keep hesitation letter term token",
                    s,
                ));
        protect[i] |= name
            || protected(w, k)
            || (literal && (filler(k) || k == "like"))
            || (k == "like" && protect_like(words, keys, i, scores[j][0]));
        if !protect[i]
            && remaining > 0
            && (filler(k)
                || (!literal
                    && has("i the a an to we my our", k)
                    && !w.ends_with(['.', '!', '?'])
                    && i + 2 < keys.len()
                    && keys[i + 1] == *k
                    && !protect[i + 1]))
        {
            rules[j] = true;
            remaining -= 1;
        }
    }
    let protect = &protect[prefix..prefix + n];
    let keys = &keys[prefix..prefix + n];
    let words = &words[prefix..prefix + n];
    let mut accepted: Vec<Range<usize>> = Vec::new();
    let mut deleted = rules.clone();
    #[cfg(test)]
    let mut blocked = vec![];
    let mut i = 0;
    while i < n {
        if scores[i][0] < DELETE {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && scores[i][0] >= DELETE {
            i += 1
        }
        let span = start..i;
        accepted.push(span.clone());
        let mut candidate = deleted.clone();
        candidate[span.clone()].fill(true);
        if let Some(_reason) = veto(words, keys, protect, &candidate, &accepted) {
            accepted.pop();
            #[cfg(test)]
            for j in span.filter(|&j| !rules[j]) {
                blocked.push((
                    j,
                    if _reason == "protected" && keys[j] == "like" && protect[j] {
                        "protected-like"
                    } else {
                        _reason
                    },
                ));
            }
        } else {
            deleted = candidate
        }
    }
    if veto(words, keys, protect, &deleted, &accepted).is_some() {
        return None;
    }
    Some(Plan {
        deleted,
        #[cfg(test)]
        rules: (0..n).filter(|&j| rules[j]).collect(),
        #[cfg(test)]
        blocked,
    })
}

fn veto(
    words: &[&str],
    keys: &[String],
    protect: &[bool],
    deleted: &[bool],
    accepted: &[Range<usize>],
) -> Option<&'static str> {
    if deleted.iter().zip(protect).any(|(d, p)| *d && *p) {
        return Some("protected");
    }
    if deleted.iter().filter(|&&d| d).count() > words.len() * 2 / 5 {
        return Some("ratio");
    }
    for span in accepted {
        let last = words[span.end - 1];
        if last.ends_with(['…', '—', '-']) || last.ends_with("...") {
            continue;
        }
        for i in span.clone() {
            if !hesitation(&keys[i])
                && !(span.end..(span.end + 8).min(keys.len()))
                    .any(|j| keys[j] == keys[i] && !deleted[j])
            {
                return Some("unsupported-cut");
            }
        }
    }
    None
}
