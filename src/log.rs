//! Activity log: the last 1000 lines, kept in %APPDATA%\mt-overseer\log.txt across restarts.

use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;

const KEEP: usize = 1000;
/// Rewrite the file once it has this many lines, so it doesn't grow forever.
const TRIM_AT: usize = 1200;

pub struct Log {
    pub lines: VecDeque<String>,
    file_lines: usize,
}

impl Log {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("mt-overseer")
            .join("log.txt")
    }

    pub fn load() -> Self {
        let text = std::fs::read_to_string(Self::path()).unwrap_or_default();
        let all: Vec<&str> = text.lines().collect();
        let lines = all[all.len().saturating_sub(KEEP)..].iter().map(|s| s.to_string()).collect();
        Self {
            lines,
            file_lines: all.len(),
        }
    }

    pub fn add(&mut self, text: &str) {
        let line = format!(
            "{}  {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            text.replace(['\r', '\n'], " ")
        );
        self.lines.push_back(line.clone());
        while self.lines.len() > KEEP {
            self.lines.pop_front();
        }
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        self.file_lines += 1;
        if self.file_lines >= TRIM_AT {
            let mut all: Vec<&str> = self.lines.iter().map(String::as_str).collect();
            all.push("");
            if std::fs::write(&path, all.join("\n")).is_ok() {
                self.file_lines = self.lines.len();
            }
        } else if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(f, "{line}");
        }
    }
}
