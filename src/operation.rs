use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;

pub(crate) struct Report(File);

impl Report {
    pub(crate) fn open() -> io::Result<Self> {
        let stdout = io::stdout();
        stdout.lock().flush()?;
        let file = File::from(rustix::io::fcntl_dupfd_cloexec(stdout.as_fd(), 3)?);
        rustix::stdio::dup2_stdout(io::stderr())?;
        Ok(Self(file))
    }

    pub(crate) fn send(&mut self, value: &serde_json::Value) -> io::Result<()> {
        writeln!(self.0, "{value}")
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        let _ = io::stdout().flush();
        let _ = rustix::stdio::dup2_stdout(&self.0);
    }
}

pub(crate) fn digest(path: &Path) -> Result<String, String> {
    crate::build_git::sha256_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}
