//! Bounded private pipes. Only this module owns children. No child can deliver text.
use super::core::{self, Word};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub const MODEL: &str = "1ed54136c9c2208a0fad4dad2ff0024f85cf15d7a79140fefa6c189451d32464";
pub const TOKENIZER: &str = "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66";
const LIMIT: u64 = 65536;
pub const WORKERS: usize = 8;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    architecture: String,
    runtime_version: String,
    minimum_macos: String,
    delete_threshold: String,
    like_threshold: String,
    files: std::collections::BTreeMap<String, String>,
}
#[derive(Clone)]
pub struct Assets {
    pub worker: PathBuf,
    pub runtime: PathBuf,
    pub model: PathBuf,
    pub tokenizer: PathBuf,
}

pub fn digest(path: &Path) -> Option<String> {
    #[link(name = "System")]
    unsafe extern "C" {
        fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
    }
    let bytes = std::fs::read(path).ok()?;
    let len = u32::try_from(bytes.len()).ok()?;
    let mut hash = [0u8; 32];
    unsafe {
        CC_SHA256(bytes.as_ptr(), len, hash.as_mut_ptr());
    }
    Some(hash.iter().map(|b| format!("{b:02x}")).collect())
}
impl Assets {
    /// The app pins the manifest at compile time. Paths are fixed, never taken from JSON.
    pub fn bundled(contents: &Path, pin: &str) -> Option<Self> {
        let root = contents.join("Resources/Cleanup/v1");
        let path = root.join("manifest.json");
        if digest(&path)?.as_str() != pin {
            return None;
        }
        let manifest: Manifest = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if manifest.version != 1
            || manifest.architecture != "arm64"
            || manifest.runtime_version != "1.32.0"
            || manifest.minimum_macos != "15.0"
            || manifest.delete_threshold != "0.9784085750579834"
            || manifest.like_threshold != "0.95"
            || manifest.files.len() != 4
        {
            return None;
        }
        let assets = Self {
            worker: contents.join("MacOS/parley-cleanup"),
            runtime: contents.join("Frameworks/libonnxruntime.1.32.0.dylib"),
            model: root.join("cleanup.onnx"),
            tokenizer: root.join("tokenizer.json"),
        };
        for (name, path) in [
            ("worker", &assets.worker),
            ("runtime", &assets.runtime),
            ("model", &assets.model),
            ("tokenizer", &assets.tokenizer),
        ] {
            if digest(path)? != *manifest.files.get(name)? {
                return None;
            }
        }
        if manifest.files.get("model")?.as_str() != MODEL
            || manifest.files.get("tokenizer")?.as_str() != TOKENIZER
        {
            return None;
        }
        Some(assets)
    }
}
#[derive(Clone, Serialize)]
pub struct Request {
    pub version: u8,
    pub take: String,
    pub unit: usize,
    pub words: Vec<String>,
    pub start: usize,
    pub count: usize,
    pub offset: usize,
    pub gaps: Vec<f64>,
}
pub fn requests(words: &[Word], take: &str) -> Vec<Request> {
    let units = core::segment(words);
    units
        .iter()
        .enumerate()
        .map(|(unit, range)| {
            let left = units[unit.saturating_sub(2)].start;
            let right = units.get(unit + 1).unwrap_or(range).end;
            Request {
                version: 1,
                take: take.into(),
                unit,
                words: words[left..right].iter().map(|w| w.text.clone()).collect(),
                start: range.start - left,
                count: range.len(),
                offset: range.start,
                gaps: range
                    .clone()
                    .map(|i| {
                        if i == 0 {
                            0.
                        } else {
                            words[i].start - words[i - 1].end
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    version: u8,
    ready: bool,
    digest: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u8,
    take: String,
    unit: usize,
    digest: String,
    scores: Vec<[f64; 2]>,
}
fn line(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(LIMIT).read_until(b'\n', &mut buf).ok()?;
    (buf.last() == Some(&b'\n')).then_some(buf)
}
struct Work {
    request: Request,
    answer: mpsc::Sender<(usize, Option<Vec<[f64; 2]>>, Duration)>,
}
struct Worker {
    child: Option<Child>,
    send: mpsc::SyncSender<Work>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // kill is nonblocking; never join a pipe thread or waitpid on the delivery path.
            let _ = child.kill();
            let _ = std::thread::Builder::new()
                .name("cleanup-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}
pub struct Pool {
    workers: Vec<Worker>,
}
impl Pool {
    pub fn start(assets: &Assets, count: usize, deadline: Instant) -> Option<Self> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let mut pool = Self {
            workers: Vec::new(),
        };
        for _ in 0..count {
            let mut command = Command::new("/usr/bin/sandbox-exec");
            command
                .args(["-p", "(version 1)(allow default)(deny network*)"])
                .arg(&assets.worker)
                .arg(&assets.runtime)
                .arg(&assets.model)
                .arg(&assets.tokenizer)
                .arg("--ready")
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            // A native crash must not write a core file containing a take.
            use std::os::unix::process::CommandExt;
            unsafe {
                command.pre_exec(|| {
                    let limit = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().ok()?;
            let mut stdin = child.stdin.take()?;
            let mut stdout = BufReader::new(child.stdout.take()?);
            let (tx, rx) = mpsc::sync_channel::<Work>(1);
            let ready = ready_tx.clone();
            pool.workers.push(Worker {
                child: Some(child),
                send: tx,
            });
            std::thread::Builder::new()
                .name("cleanup-pipe".into())
                .spawn(move || {
                    let valid = line(&mut stdout)
                        .and_then(|s| serde_json::from_slice::<Ready>(&s).ok())
                        .is_some_and(|r| r.version == 1 && r.ready && r.digest == MODEL);
                    let _ = ready.send(valid);
                    if !valid {
                        return;
                    }
                    while let Ok(work) = rx.recv() {
                        let start = Instant::now();
                        let r = work.request;
                        let result = (|| {
                            let bytes = serde_json::to_vec(&r).ok()?;
                            if bytes.len() + 1 > LIMIT as usize {
                                return None;
                            }
                            stdin.write_all(&bytes).ok()?;
                            stdin.write_all(b"\n").ok()?;
                            stdin.flush().ok()?;
                            let reply: Reply = serde_json::from_slice(&line(&mut stdout)?).ok()?;
                            if reply.version != 1
                                || reply.take != r.take
                                || reply.unit != r.unit
                                || reply.digest != MODEL
                                || reply.scores.len() != r.count
                                || reply
                                    .scores
                                    .iter()
                                    .flatten()
                                    .any(|p| !(0.0..=1.0).contains(p))
                            {
                                return None;
                            }
                            Some(
                                reply
                                    .scores
                                    .into_iter()
                                    .map(|p| [f64::from(p[0] as f32), f64::from(p[1] as f32)])
                                    .collect(),
                            )
                        })();
                        let failed = result.is_none();
                        let _ = work.answer.send((r.unit, result, start.elapsed()));
                        if failed {
                            return;
                        }
                    }
                })
                .ok()?;
        }
        for _ in 0..count {
            if !ready_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()?
            {
                return None;
            }
        }
        Some(pool)
    }
    /// Dynamic scheduling: long windows cannot hold a fixed lane's entire tail.
    pub fn score(
        &self,
        requests: Vec<Request>,
        deadline: Instant,
    ) -> Option<(Vec<Vec<[f64; 2]>>, Vec<Duration>)> {
        let n = requests.len();
        if n == 0 || self.workers.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let mut pending = requests.into_iter();
        let mut assigned = vec![None; self.workers.len()];
        let mut scores = vec![Vec::new(); n];
        let mut timings = Vec::with_capacity(n);
        for (lane, worker) in self.workers.iter().enumerate() {
            if let Some(request) = pending.next() {
                assigned[lane] = Some(request.unit);
                worker
                    .send
                    .try_send(Work {
                        request,
                        answer: tx.clone(),
                    })
                    .ok()?;
            }
        }
        for _ in 0..n {
            let (unit, result, duration) = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()?;
            if Instant::now() >= deadline || unit >= n || !scores[unit].is_empty() {
                return None;
            }
            scores[unit] = result?;
            timings.push(duration);
            let lane = assigned.iter().position(|&u| u == Some(unit))?;
            assigned[lane] = None;
            if let Some(request) = pending.next() {
                assigned[lane] = Some(request.unit);
                self.workers[lane]
                    .send
                    .try_send(Work {
                        request,
                        answer: tx.clone(),
                    })
                    .ok()?;
            }
        }
        Some((scores, timings))
    }
}
