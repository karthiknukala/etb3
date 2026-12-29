use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, SeekFrom},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub seconds: u64,
    pub output_bytes: u64,
}

impl Limits {
    pub fn validate(&self) -> Result<()> {
        if self.seconds == 0 || self.output_bytes == 0 {
            return Err("tool time and output limits must be positive".into());
        }
        Ok(())
    }

    pub fn run(&self, command: &mut Command) -> Result<Output> {
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let mut child = command
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?)
            .spawn()?;
        let start = Instant::now();
        let timeout = Duration::from_secs(self.seconds);
        let status = loop {
            let error = if stdout
                .metadata()?
                .len()
                .saturating_add(stderr.metadata()?.len())
                > self.output_bytes
            {
                Some("tool exceeded its configured output limit")
            } else if let Some(status) = child.try_wait()? {
                break status;
            } else if start.elapsed() >= timeout {
                Some("tool exceeded its configured time limit")
            } else {
                None
            };
            if let Some(error) = error {
                let _ = child.kill();
                child.wait()?;
                return Err(error.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        stdout.seek(SeekFrom::Start(0))?;
        stderr.seek(SeekFrom::Start(0))?;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let limit = self.output_bytes.saturating_add(1);
        stdout.take(limit).read_to_end(&mut out)?;
        stderr
            .take(limit.saturating_sub(out.len() as u64))
            .read_to_end(&mut err)?;
        if out.len() as u64 + err.len() as u64 > self.output_bytes {
            return Err("tool exceeded its configured output limit".into());
        }
        Ok(Output {
            status,
            stdout: out,
            stderr: err,
        })
    }

    pub fn batch(&self, command: &mut Command) -> Result<Output> {
        self.run(command.stdin(Stdio::null()))
    }
}
