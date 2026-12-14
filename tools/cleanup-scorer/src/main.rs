use ort::{
    AsPointer,
    session::Session,
    value::{DynValue, Tensor},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, Read, Write},
    path::PathBuf,
};
use tokenizers::Tokenizer;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    take: String,
    unit: usize,
    words: Vec<String>,
    start: usize,
    count: usize,
    offset: usize,
    gaps: Vec<f64>,
}
impl Request {
    fn validate(&self) -> Result<()> {
        if self.version != 1
            || self.take.trim().is_empty()
            || self.take.len() > 128
            || self.take.contains(char::is_control)
            || self.words.len() > 100
            || self.start > 50
            || !(1..=25).contains(&self.count)
            || self.start + self.count > self.words.len()
            || self.words.len() - self.start - self.count > 25
            || self.offset < self.start
            || self.offset.checked_add(self.count).is_none()
            || self.unit > self.offset
            || self.start < self.unit.min(2)
            || self.start > self.unit.min(2) * 25
            || !(self.unit.saturating_sub(2)..=self.unit.saturating_sub(2).saturating_mul(25))
                .contains(&(self.offset - self.start))
            || self.words.iter().any(|w| {
                w.is_empty() || w.contains(char::is_whitespace) || w.contains(char::is_control)
            })
            || self.gaps.len() != self.count
            || self.gaps.iter().any(|g| !g.is_finite())
            || (self.offset == 0 && self.gaps[0] != 0.)
            || self.gaps[1..].iter().any(|g| *g >= 0.5)
        {
            return Err("invalid request".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Take {
    version: u8,
    take: String,
    units: Vec<Request>,
}
#[derive(Serialize)]
struct Reply<'a> {
    version: u8,
    take: &'a str,
    digest: &'a str,
    scores: Vec<Vec<[f64; 2]>>,
}
struct Chunk {
    ids: Vec<i64>,
    positions: Vec<i64>,
    features: Vec<f32>,
}
impl Chunk {
    fn new() -> Self {
        Self {
            ids: vec![101],
            positions: vec![],
            features: vec![],
        }
    }
    fn finish(mut self, out: &mut Vec<Self>) {
        if !self.positions.is_empty() {
            self.ids.push(102);
            out.push(self)
        }
    }
}

// Python feature keys deliberately retain parentheses and straight apostrophes.
fn features(r: &Request, keys: &[String], i: usize) -> [f32; 14] {
    let j = i - r.start;
    let word = &r.words[i];
    let prev = i.checked_sub(1).map_or("", |p| r.words[p].as_str());
    let k = &keys[i];
    let gap = r.gaps[j];
    let flag = |v: bool| u8::from(v) as f32;
    [
        flag(word.ends_with(',')),
        flag(word.ends_with(['-', '…']) || word.ends_with("...")),
        flag(word.starts_with(char::is_uppercase)),
        flag(prev.ends_with(',')),
        flag(keys[i + 1..].iter().take(8).any(|s| s == k)),
        flag(keys.get(i + 1) == Some(k)),
        flag(matches!(k.as_str(), "uh" | "um" | "er" | "erm" | "uhm")),
        flag(k == "like"),
        gap.clamp(0., 2.) as f32,
        flag(gap >= 0.5),
        flag(prev.ends_with(['.', '?', '!'])),
        (((r.offset + j) as f64 / 50.).min(1.)) as f32,
        flag(matches!(
            k.as_str(),
            "okay" | "so" | "also" | "now" | "anyway" | "alright"
        )),
        flag(k == "and" && r.words.get(i + 1).is_some_and(|w| w == "then")),
    ]
}
fn chunks(tok: &Tokenizer, r: &Request) -> Result<Vec<Chunk>> {
    r.validate()?;
    let encoded = tok.encode(r.words.as_slice(), false)?;
    let mut groups = vec![vec![]; r.words.len()];
    for (&id, &index) in encoded.get_ids().iter().zip(encoded.get_word_ids()) {
        groups
            .get_mut(index.ok_or("missing index")? as usize)
            .ok_or("bad index")?
            .push(i64::from(id));
    }
    let keys: Vec<_> = r
        .words
        .iter()
        .map(|s| {
            s.to_lowercase()
                .trim_matches(['.', ',', ';', ':', '!', '?', '"', '“', '”'])
                .replace('’', "'")
        })
        .collect();
    let mut chunk = Chunk::new();
    let mut out = vec![];
    for (i, mut group) in groups.into_iter().enumerate() {
        if group.is_empty() {
            group.push(100)
        }
        if group.len() > 510 {
            return Err("word too long".into());
        }
        if chunk.ids.len() + group.len() > 511 {
            chunk.finish(&mut out);
            chunk = Chunk::new()
        }
        if (r.start..r.start + r.count).contains(&i) {
            chunk.positions.push(chunk.ids.len() as i64);
            chunk.features.extend(features(r, &keys, i));
        }
        chunk.ids.extend(group);
    }
    chunk.finish(&mut out);
    Ok(out)
}
fn score(session: &Session, tok: &Tokenizer, r: &Request) -> Result<Vec<[f64; 2]>> {
    let mut scores = vec![];
    for c in chunks(tok, r)? {
        let n = c.positions.len();
        let ids = Tensor::from_array(([1, c.ids.len()], c.ids))?;
        let positions = Tensor::from_array(([n], c.positions))?;
        let features = Tensor::from_array(([n, 14], c.features))?;
        let names = [c"ids".as_ptr(), c"positions".as_ptr(), c"features".as_ptr()];
        let inputs = [ids.ptr(), positions.ptr(), features.ptr()];
        let output_names = [c"scores".as_ptr()];
        let mut output = std::ptr::null_mut();
        let inner = session.inner();
        // CPU only: independent input/output tensors for each Run. No mutable Rust
        // Session aliases or shared I/O bindings. The frozen CPU graph has no state.
        // ort's high-level mutable run API also supports other, nonconcurrent EPs;
        // use the C API here only after explicitly disabling automatic EP selection.
        unsafe {
            ort::Error::result_from_status((ort::api().Run)(
                inner.ptr().cast_mut(),
                std::ptr::null(),
                names.as_ptr(),
                inputs.as_ptr(),
                3,
                output_names.as_ptr(),
                1,
                &mut output,
            ))?;
        }
        let output = unsafe {
            DynValue::from_ptr(
                std::ptr::NonNull::new(output).ok_or("missing output")?,
                Some(session.allocator()),
            )
        };
        let (shape, data) = output.try_extract_tensor::<f32>()?;
        if **shape != [n as i64, 2] || data.iter().any(|p| !(0.0..=1.).contains(p)) {
            return Err("invalid output".into());
        }
        scores.extend(
            data.as_chunks::<2>()
                .0
                .iter()
                .map(|p| [f64::from(p[0]), f64::from(p[1])]),
        );
    }
    if scores.len() != r.count {
        return Err("wrong count".into());
    }
    Ok(scores)
}
fn run() -> Result<()> {
    tokenizers::utils::parallelism::set_parallelism(false);
    let mut args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let ready = args.last().is_some_and(|a| a.as_os_str() == "--ready");
    if ready {
        args.pop();
    }
    let [runtime, model, tokenizer] = args.as_slice() else {
        return Err("arguments".into());
    };
    if !runtime.is_absolute() {
        return Err("absolute runtime path required".into());
    }
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos: u32, priority: i32) -> i32;
    }
    unsafe {
        pthread_set_qos_class_self_np(0x19, 0); // QOS_CLASS_USER_INITIATED for Finish latency.
    }
    let env = ort::init_from(runtime)?.build()?;
    let mut hash = Sha256::new();
    let mut file = std::fs::File::open(model)?;
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let digest = format!("{:x}", hash.finalize());
    let session = Session::builder(&env)?
        .with_auto_device(ort::session::builder::AutoDevicePolicy::PreferCPU)
        .map_err(|_| "cpu")?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(|_| "arena")?
        .with_memory_pattern(false)
        .map_err(|_| "pattern")?
        .with_intra_threads(4)
        .map_err(|_| "threads")?
        .with_inter_threads(1)
        .map_err(|_| "threads")?
        .commit_from_file(model)?;
    let mut tok = Tokenizer::from_file(tokenizer)?;
    tok.with_truncation(None)?.with_padding(None);
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    if ready {
        // Compile and execute the CPU graph before announcing readiness.
        let warm = Request {
            version: 1,
            take: "warm".into(),
            unit: 0,
            words: vec!["Please".into(), "continue".into(), "now.".into()],
            start: 0,
            count: 3,
            offset: 0,
            gaps: vec![0.; 3],
        };
        let _ = score(&session, &tok, &warm)?;
        writeln!(
            output,
            "{}",
            serde_json::json!({"version":2,"ready":true,"backend":"cpu-f32","digest":digest})
        )?;
        output.flush()?;
    }
    loop {
        let mut line = vec![];
        if input.by_ref().take(LIMIT).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.last() != Some(&b'\n') {
            return Err("invalid framing".into());
        }
        let r: Take = serde_json::from_slice(&line)?;
        if r.version != 2
            || r.units.is_empty()
            || r.units.len() > 20_000
            || r.units.iter().any(|u| u.take != r.take)
        {
            return Err("invalid take".into());
        }
        let lanes: usize = 4;
        let at = std::sync::atomic::AtomicUsize::new(0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..lanes.min(r.units.len()) {
                let tx = tx.clone();
                let at = &at;
                let units = &r.units;
                let session = &session;
                let tok = &tok;
                scope.spawn(move || {
                    loop {
                        let i = at.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(req) = units.get(i) else {
                            break;
                        };
                        let _ = tx.send((i, score(session, tok, req)));
                    }
                });
            }
        });
        drop(tx);
        let mut scores = vec![Vec::new(); r.units.len()];
        for (i, result) in rx {
            scores[i] = result?;
        }
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
        serde_json::to_writer(
            &mut output,
            &Reply {
                version: 2,
                take: &r.take,
                digest: &digest,
                scores,
            },
        )?;
        writeln!(output)?;
        output.flush()?;
    }
}
fn main() -> std::process::ExitCode {
    // macOS has no parent-death signal. Exit even if inference is stuck when Parley quits.
    unsafe extern "C" {
        fn getppid() -> std::ffi::c_int;
    }
    let parent = unsafe { getppid() };
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if unsafe { getppid() } != parent {
                std::process::exit(0);
            }
        }
    });
    std::panic::set_hook(Box::new(|_| eprintln!("cleanup scorer failed")));
    if run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!("cleanup scorer failed");
        std::process::ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests;
