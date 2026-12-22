//! The journal of a department run: `runs/<task>/state.json`. It is written
//! atomically (a temporary file, then a rename) on every step transition, on
//! spend and on outward actions, so a gateway that dies mid-run can continue
//! the workflow at the interrupted step after it starts again. It is removed
//! when the run ends; a graceful stop of the server keeps it.

use crate::i18n::sayf;
use crate::workflow::Checkpoint;
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

pub const FILE: &str = "state.json";
/// A journal that could not be read is moved aside under this name, so it
/// can be looked at and does not stop the next start.
pub const BROKEN: &str = "state.broken.json";
const VERSION: u32 = 1;
const TEMP_PREFIX: &str = ".state-";

/// What the next launch of the task does with the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pending {
    /// Continue at the interrupted step by itself.
    Auto,
    /// Continue at the interrupted step, but only after the owner says so.
    Hold,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunState {
    pub version: u32,
    pub task: String,
    pub department: String,
    /// Id of the run that wrote it last.
    pub run: String,
    pub workflow: String,
    /// Step ids of the workflow, to notice that it changed in between.
    pub steps: Vec<String>,
    /// The step being executed, loop counters and finished steps.
    pub checkpoint: Checkpoint,
    /// Agent sessions of the run (member ids).
    pub sessions: Vec<String>,
    /// Spend of the task so far, the same as on its card.
    pub usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Time the run was actually going, downtime not counted.
    pub active_ms: u64,
    /// The current step already did something outward (push, post, mail).
    pub outward: bool,
    /// Restarts of the server that cut off the current step, graceful ones
    /// not counted.
    pub interruptions: u32,
    /// The last stop was a graceful one (SIGINT, service stop).
    pub graceful: bool,
    /// Set after a restart; the launch that follows continues the run.
    pub resume: Option<Pending>,
    /// The mentor preset in force for this run.
    pub mentor: Option<String>,
    pub started_ms: u64,
}

impl Default for RunState {
    fn default() -> Self {
        Self {
            version: VERSION,
            task: String::new(),
            department: String::new(),
            run: String::new(),
            workflow: String::new(),
            steps: Vec::new(),
            checkpoint: Checkpoint::default(),
            sessions: Vec::new(),
            usd: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            active_ms: 0,
            outward: false,
            interruptions: 0,
            graceful: false,
            resume: None,
            mentor: None,
            started_ms: 0,
        }
    }
}

/// Replaces the journal only after the complete new JSON is on disk.
pub fn save(run_dir: &Path, state: &RunState) -> io::Result<()> {
    fs::create_dir_all(run_dir)?;
    let temp = run_dir.join(format!(
        "{TEMP_PREFIX}{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        serde_json::to_writer(&mut file, state).map_err(io::Error::other)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, run_dir.join(FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// The journal of the run folder; `Ok(None)` when there is none. A file that
/// is not a whole journal of this version is an error.
pub fn load(run_dir: &Path) -> io::Result<Option<RunState>> {
    let bytes = match fs::read(run_dir.join(FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let state: RunState = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if state.version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown journal version {}", state.version),
        ));
    }
    if state.task.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "journal without a task",
        ));
    }
    Ok(Some(state))
}

/// Removes the journal and any temporary file a crash left behind.
pub fn clear(run_dir: &Path) -> io::Result<()> {
    if let Ok(entries) = fs::read_dir(run_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(TEMP_PREFIX) && name.ends_with(".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    match fs::remove_file(run_dir.join(FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Moves an unreadable journal aside.
pub fn set_aside(run_dir: &Path) -> io::Result<()> {
    fs::rename(run_dir.join(FILE), run_dir.join(BROKEN))
}

/// The journal of one running run, shared by the run manager (spend, outward
/// actions) and the workflow (step transitions). Single-threaded.
pub struct Journal {
    dir: PathBuf,
    pub state: RefCell<RunState>,
    /// Active time before the current stretch of going.
    base_ms: Cell<u64>,
    /// Since when the run is going; `None` while it waits for the owner.
    since: Cell<Option<Instant>>,
    failure: RefCell<Option<String>>,
}

impl Journal {
    pub fn new(dir: PathBuf, state: RunState, going: bool) -> Rc<Self> {
        let base_ms = state.active_ms;
        Rc::new(Self {
            dir,
            state: RefCell::new(state),
            base_ms: Cell::new(base_ms),
            since: Cell::new(going.then(Instant::now)),
            failure: RefCell::new(None),
        })
    }

    pub fn active_ms(&self) -> u64 {
        let going = self.since.get().map_or(0, |since| {
            u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        self.base_ms.get().saturating_add(going)
    }

    /// The run starts going (again) after waiting for the owner.
    pub fn go(&self) {
        if self.since.get().is_none() {
            self.since.set(Some(Instant::now()));
        }
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.borrow().clone()
    }

    /// Latch the first failure so a later successful write cannot hide it.
    pub fn save(&self) -> anyhow::Result<()> {
        if let Some(error) = self.failure() {
            anyhow::bail!("{error}");
        }
        let mut state = self.state.borrow_mut();
        state.active_ms = self.active_ms();
        // A write can fail for a moment (an antivirus holding the file on
        // Windows): retry a few times before latching the failure.
        let mut written = save(&self.dir, &state);
        for _ in 0..3 {
            if written.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            written = save(&self.dir, &state);
        }
        if let Err(error) = written {
            let message = sayf!(
                "Журнал запуска {} не записан: {error}",
                "The run journal of {} was not written: {error}",
                state.task
            );
            crate::server_diag!("{message}");
            *self.failure.borrow_mut() = Some(message.clone());
            anyhow::bail!("{message}");
        }
        Ok(())
    }

    /// A step transition of the workflow. A new step (or a new round of the
    /// same one) starts its own count of interruptions.
    pub fn checkpoint(&self, checkpoint: &Checkpoint) -> anyhow::Result<()> {
        {
            let mut state = self.state.borrow_mut();
            if state.checkpoint.count != checkpoint.count
                || state.checkpoint.step != checkpoint.step
            {
                state.interruptions = 0;
            }
            state.checkpoint = checkpoint.clone();
        }
        self.save()
    }

    /// Mirrors the outward flag of the silence tracker; written when it changes.
    pub fn set_outward(&self, outward: bool) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let changed = state.outward != outward;
            state.outward = outward;
            changed
        };
        if changed {
            let _ = self.save();
        }
    }

    pub fn spent(&self, usd: f64, input: u64, output: u64) {
        {
            let mut state = self.state.borrow_mut();
            state.usd += usd;
            state.input_tokens += input;
            state.output_tokens += output;
        }
        let _ = self.save();
    }

    /// The server stops gracefully: keep the journal for the next start.
    pub fn stopped_gracefully(&self) {
        self.state.borrow_mut().graceful = true;
        let _ = self.save();
    }

    pub fn clear(&self) {
        if let Err(error) = clear(&self.dir) {
            crate::server_diag!(
                "{}",
                sayf!(
                    "журнал запуска не удалён: {error}",
                    "the run journal was not removed: {error}"
                )
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::StepRecord;
    use agentsflow_events::AgentId;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("agentsflow-state-{}", uuid::Uuid::new_v4()))
    }

    fn sample() -> RunState {
        RunState {
            task: "t1".into(),
            department: "pr".into(),
            workflow: "pr".into(),
            steps: vec!["do".into(), "review".into()],
            checkpoint: Checkpoint {
                step: "review".into(),
                count: 1,
                loops: [("review".to_owned(), 1)].into_iter().collect(),
                history: vec![StepRecord {
                    step: "do".into(),
                    agent: AgentId::from("pr:writer:t1"),
                    output: "черновик".into(),
                }],
            },
            usd: 0.25,
            active_ms: 1_500,
            outward: true,
            interruptions: 1,
            resume: Some(Pending::Hold),
            mentor: Some("opus".into()),
            started_ms: 7,
            ..Default::default()
        }
    }

    #[test]
    fn round_trip_and_atomic_replacement() {
        let dir = dir();
        assert_eq!(load(&dir).unwrap(), None);
        let mut state = sample();
        save(&dir, &state).unwrap();
        assert_eq!(load(&dir).unwrap(), Some(state.clone()));
        state.checkpoint.step = "fix".into();
        save(&dir, &state).unwrap();
        assert_eq!(load(&dir).unwrap(), Some(state));
        // Only the journal is left: the temporary file became it.
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![FILE.to_owned()]);
        // A crash between writing the temporary file and the rename leaves
        // the old journal whole; clearing removes both.
        fs::write(dir.join(".state-dead.tmp"), b"{\"task\":").unwrap();
        assert!(load(&dir).unwrap().is_some());
        clear(&dir).unwrap();
        assert_eq!(load(&dir).unwrap(), None);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_checkpoint_stays_failed_even_after_the_path_is_fixed() {
        let path = dir();
        fs::write(&path, b"not a directory").unwrap();
        let journal = Journal::new(path.clone(), sample(), true);
        let error = journal.checkpoint(&Checkpoint::default()).unwrap_err();
        assert!(error.to_string().contains("не записан"));
        fs::remove_file(path).unwrap();
        assert_eq!(journal.save().unwrap_err().to_string(), error.to_string());
    }

    #[test]
    fn a_half_written_or_foreign_file_is_an_error() {
        let dir = dir();
        fs::create_dir_all(&dir).unwrap();
        let bad: [&[u8]; 5] = [
            b"{\"task\":",
            b"[]",
            b"{}",
            b"{\"version\":99,\"task\":\"t\"}",
            b"\xff\xfe",
        ];
        for bad in bad {
            fs::write(dir.join(FILE), bad).unwrap();
            assert_eq!(load(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        set_aside(&dir).unwrap();
        assert_eq!(load(&dir).unwrap(), None);
        assert!(dir.join(BROKEN).is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_journal_counts_active_time_and_interruptions_per_step() {
        let dir = dir();
        let journal = Journal::new(dir.clone(), sample(), false);
        // Waiting for the owner is not active time.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(journal.active_ms(), 1_500);
        journal.go();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(journal.active_ms() >= 1_520);
        // The same step again keeps its count, the next one starts at zero.
        let same = journal.state.borrow().checkpoint.clone();
        journal.checkpoint(&same).unwrap();
        assert_eq!(journal.state.borrow().interruptions, 1);
        let next = Checkpoint {
            step: "fix".into(),
            count: 2,
            ..same
        };
        journal.checkpoint(&next).unwrap();
        assert_eq!(journal.state.borrow().interruptions, 0);
        let saved = load(&dir).unwrap().unwrap();
        assert_eq!(saved.checkpoint.step, "fix");
        assert!(saved.active_ms >= 1_520);
        journal.spent(0.5, 10, 5);
        assert!((load(&dir).unwrap().unwrap().usd - 0.75).abs() < 1e-9);
        journal.clear();
        assert_eq!(load(&dir).unwrap(), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
