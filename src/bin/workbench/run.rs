//! The file and subprocess protocol shared with `etb verify`.
use evidential_toolbus::{
    Result, sal,
    workflow::{Event, Profile},
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Project {
    pub model_name: String,
    pub profile: Profile,
    pub pvs_config: Option<PathBuf>,
    executable: PathBuf,
    run_root: PathBuf,
}

impl Project {
    pub fn open() -> Result<(Self, String, String)> {
        let args: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        let [root, executable, profile, model, pvs @ ..] = args.as_slice() else {
            return Err(
                "usage: etb-workbench RUN_DIRECTORY ETB PROFILE MODEL.sxml [PVS_CONFIG]".into(),
            );
        };
        if pvs.len() > 1 {
            return Err("expected at most one PVS configuration".into());
        }
        fs::create_dir_all(root)?;
        let profile = Profile::read(profile)?;
        let rules = fs::read_to_string(&profile.rules)?;
        let source = fs::read_to_string(model)?;
        sal::import(&source)?;
        let project = Self {
            model_name: model
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            profile,
            pvs_config: pvs.first().map(|p| p.canonicalize()).transpose()?,
            executable: executable.canonicalize()?,
            run_root: root.canonicalize()?,
        };
        Ok((project, source, rules))
    }

    pub fn launch(&self, model: &str, rules: &str) -> Result<Job> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = self.run_root.join(format!("{now}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let sxml = dir.join("model.sxml");
        let config = dir.join("search.json");
        let mut profile = self.profile.clone();
        profile.rules = dir.join("workflow.dl");
        fs::write(&sxml, model)?;
        fs::write(&profile.rules, rules)?;
        fs::write(&config, serde_json::to_vec_pretty(&profile)?)?;

        let log = dir.join("events.jsonl");
        let mut command = Command::new(&self.executable);
        command
            .arg("verify")
            .arg(config)
            .arg(sxml)
            .arg("--events")
            .arg("--cancel-file")
            .arg(dir.join("cancel"))
            .stdin(Stdio::null())
            .stdout(File::create(dir.join("result.json"))?)
            .stderr(File::create(&log)?);
        if let Some(config) = &self.pvs_config {
            command.arg("--pvs").arg(config).arg(dir.join("pvs"));
        }
        Ok(Job {
            dir,
            log: BufReader::new(File::open(log)?),
            partial: Vec::new(),
            child: command.spawn()?,
        })
    }
}

pub struct Job {
    pub dir: PathBuf,
    log: BufReader<File>,
    partial: Vec<u8>,
    child: Child,
}

#[derive(Default)]
pub struct Batch {
    pub events: Vec<Event>,
    pub diagnostics: String,
    pub more: bool,
    pub finished: Option<Completion>,
}

pub struct Completion {
    pub status: ExitStatus,
    pub output: String,
    pub summary: &'static str,
}

impl Job {
    pub fn poll(&mut self) -> Result<Batch> {
        // Only EOF observed *after* exit means all events have been drained.
        let exit = self.child.try_wait()?;
        let mut batch = Batch::default();
        batch.more = !batch.read_log(&mut self.log, &mut self.partial, exit.is_some())?;
        if !batch.more
            && let Some(status) = exit
        {
            let output = fs::read_to_string(self.dir.join("result.json"))?;
            batch.finished = Some(Completion {
                status,
                summary: summary(&output),
                output,
            });
        }
        Ok(batch)
    }
}

impl Batch {
    /// Return true at EOF. A live writer may still be in the middle of a UTF-8 character.
    fn read_log(
        &mut self,
        log: &mut impl BufRead,
        partial: &mut Vec<u8>,
        exited: bool,
    ) -> Result<bool> {
        for _ in 0..256 {
            log.read_until(b'\n', partial)?;
            if partial.is_empty() || (!exited && !partial.ends_with(b"\n")) {
                return Ok(true);
            }
            match serde_json::from_slice(partial) {
                Ok(event) => self.events.push(event),
                Err(_) => self.diagnostics.push_str(&String::from_utf8_lossy(partial)),
            }
            partial.clear();
        }
        Ok(false)
    }
}

/// The search result alone never establishes that PVS replay succeeded.
fn summary(output: &str) -> &'static str {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(output) else {
        return "Run complete";
    };
    let conclusion = &report["search"]["conclusion"];
    if conclusion.get("Candidate").is_some() {
        match report["pvs_replay"]["verified"].as_bool() {
            Some(true) => "PVS replay verified",
            Some(false) => "PVS replay failed",
            None => "Proof candidate",
        }
    } else if conclusion.get("Counterexample").is_some() {
        "Counterexample"
    } else if conclusion["Unknown"] == "cancelled" {
        "Cancelled"
    } else if conclusion.get("Unknown").is_some() {
        "Unknown"
    } else {
        "Run complete"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_search_candidates_from_replayed_proofs() {
        let candidate = r#"{"search":{"conclusion":{"Candidate":{}}},"pvs_replay":null}"#;
        assert_eq!(summary(candidate), "Proof candidate");
        assert_eq!(
            summary(&candidate.replace("null", r#"{"verified":true}"#)),
            "PVS replay verified"
        );
        assert_eq!(
            summary(&candidate.replace("null", r#"{"verified":false}"#)),
            "PVS replay failed"
        );
        assert_eq!(
            summary(r#"{"search":{"conclusion":{"Unknown":"cancelled"}}}"#),
            "Cancelled"
        );
    }

    #[test]
    fn partial_event_and_unterminated_diagnostic() -> Result<()> {
        let mut partial = vec![];
        let mut batch = Batch::default();
        let event = r#"{"step":7,"phase":"scan","decision":"keep → push","snapshot_id":"s","frames":[],"obligations":[],"derivations":[],"queries":{},"solver_answers":{}}"#;
        let (mut start, mut end) = event.as_bytes().split_at(event.find('→').unwrap() + 1);
        batch.read_log(&mut start, &mut partial, false)?;
        batch.read_log(&mut end, &mut partial, false)?;
        assert!(batch.events.is_empty());
        batch.read_log(&mut &b"\netb: stopped"[..], &mut partial, true)?;
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.events[0].decision, "keep → push");
        assert_eq!(batch.diagnostics, "etb: stopped");
        Ok(())
    }

    #[test]
    fn drain_more_than_one_batch_after_exit() -> Result<()> {
        let text = "warning\n".repeat(300);
        let mut log = text.as_bytes();
        let mut partial = vec![];
        let mut batch = Batch::default();
        assert!(!batch.read_log(&mut log, &mut partial, true)?);
        assert!(batch.read_log(&mut log, &mut partial, true)?);
        assert_eq!(batch.diagnostics, text);
        Ok(())
    }
}
