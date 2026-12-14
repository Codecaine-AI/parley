use super::guard::{hesitation, key};

fn terminal(s: &str) -> bool {
    s.ends_with(['.', '!', '?', '…'])
}
fn capitalize(s: &str) -> String {
    let mut chars = s.char_indices();
    let Some((mut i, mut c)) = chars.next() else {
        return s.into();
    };
    if matches!(c, '“' | '"' | '‘' | '\'') {
        let Some(next) = chars.next() else {
            return s.into();
        };
        (i, c) = next;
    }
    if c.is_lowercase() {
        format!("{}{}{}", &s[..i], c.to_uppercase(), chars.as_str())
    } else {
        s.into()
    }
}
fn clause(words: &[&str], keys: &[String], i: usize, left: &str) -> bool {
    let Some(next) = words.get(i + 1) else {
        return false;
    };
    let subject = next
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(keys[i].as_str(), "and" | "but" | "so" | "or")
        && matches!(
            subject.as_str(),
            "i" | "we" | "you" | "they" | "he" | "she" | "it" | "this" | "that"
        )
        && !matches!(key(left).as_str(), "and" | "but" | "or" | "so" | "then")
}

pub fn render(words: &[&str], keys: &[String], deleted: &[bool]) -> Option<(String, Vec<usize>)> {
    let mut output: Vec<String> = vec![];
    let mut kept = vec![];
    let mut start = 0;
    for i in 0..=words.len() {
        if deleted.get(i) == Some(&true) {
            continue;
        }
        let mut cap = false;
        if start < i {
            let last = words[i - 1];
            let mark = ["...", ".", "!", "?", "…"].into_iter().find(|mark| {
                last.strip_suffix(mark)
                    .is_some_and(|stem| !stem.ends_with('.'))
            });
            if let Some(left) = output.last_mut() {
                let bare = left.trim_end_matches(',');
                if terminal(bare) {
                    left.truncate(bare.len())
                }
                if !terminal(left) {
                    if let Some(mark) = mark {
                        left.truncate(left.trim_end_matches([',', ';', ':']).len());
                        left.push_str(mark);
                    } else if left.ends_with(',') && keys[start..i].iter().all(|s| hesitation(s)) {
                        let comma = clause(words, keys, i, left);
                        left.truncate(left.trim_end_matches(',').len());
                        if comma {
                            left.push(',')
                        }
                    }
                }
                if left.is_empty() {
                    return None;
                }
            }
            cap = output.last().is_none_or(|s| terminal(s));
        }
        if let Some(w) = words.get(i) {
            kept.push(i);
            output.push(if cap { capitalize(w) } else { w.to_string() });
        }
        start = i + 1;
    }
    // Verify each survivor against its source. Only seams can change case or marks.
    if kept.is_empty() || kept.len() != output.len() {
        return None;
    }
    for (&i, w) in kept.iter().zip(&output) {
        let source = words[i];
        let allowed = if i > 0 && deleted[i - 1] {
            capitalize(source)
        } else {
            source.into()
        };
        if w == source || *w == allowed {
            continue;
        }
        if deleted.get(i + 1) != Some(&true) {
            return None;
        }
        let stem = |s: &str| {
            s.trim_end_matches([',', ';', ':', '.', '!', '?', '…'])
                .len()
        };
        if w[..stem(w)] != source[..stem(source)] && w[..stem(w)] != allowed[..stem(&allowed)] {
            return None;
        }
    }
    Some((output.join(" "), kept))
}
