use std::io::{IsTerminal, Write, stdout};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const GRAY: &str = "\x1b[90m";
pub const GREEN: &str = "\x1b[32m";
pub const CYAN: &str = "\x1b[36m";
pub const RED: &str = "\x1b[31m";
pub const YELLOW: &str = "\x1b[33m";
pub const MAGENTA: &str = "\x1b[35m";

struct SpinnerState {
    action: String,
    target: String,
    frame: &'static str,
    running: bool,
}

pub struct LiveSpinner {
    state: Arc<Mutex<SpinnerState>>,
    handle: Option<JoinHandle<()>>,
    is_tty: bool,
}

#[derive(Clone)]
pub struct SpinnerUpdater {
    state: Arc<Mutex<SpinnerState>>,
}

impl SpinnerUpdater {
    pub fn update(&self, action: &str, target: &str) {
        let mut guard = self.state.lock().unwrap();
        guard.action.clear();
        guard.action.push_str(action);
        guard.target.clear();
        guard.target.push_str(target);
    }
}

fn render_spinner_line(out: &mut std::io::Stdout, state: &SpinnerState) {
    if state.target.is_empty() {
        let _ = write!(
            out,
            "\r\x1b[2K{CYAN}{}{RESET} {}...",
            state.frame, state.action
        );
    } else {
        let _ = write!(
            out,
            "\r\x1b[2K{CYAN}{}{RESET} {} {GRAY}{}{RESET}...",
            state.frame, state.action, state.target
        );
    }
    let _ = out.flush();
}

impl LiveSpinner {
    pub fn start(initial_action: &str) -> Self {
        Self::start_with_progress(initial_action, true)
    }

    pub fn start_silent(initial_action: &str) -> Self {
        Self::start_with_progress(initial_action, false)
    }

    fn start_with_progress(initial_action: &str, show_progress: bool) -> Self {
        let is_tty = show_progress && stdout().is_terminal();
        let state = Arc::new(Mutex::new(SpinnerState {
            action: initial_action.to_string(),
            target: String::new(),
            frame: "⠋",
            running: true,
        }));

        let handle = if is_tty {
            let mut out = stdout();
            let _ = write!(out, "\x1b[?25l");
            let _ = out.flush();

            let state_clone = Arc::clone(&state);
            Some(tokio::spawn(async move {
                const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let mut idx = 0;
                let mut out = stdout();
                loop {
                    {
                        let mut guard = state_clone.lock().unwrap();
                        if !guard.running {
                            break;
                        }
                        guard.frame = FRAMES[idx % FRAMES.len()];
                        render_spinner_line(&mut out, &guard);
                    }
                    idx += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }))
        } else {
            None
        };

        Self {
            state,
            handle,
            is_tty,
        }
    }

    pub fn update(&self, action: &str, target: &str) {
        let mut guard = self.state.lock().unwrap();
        guard.action.clear();
        guard.action.push_str(action);
        guard.target.clear();
        guard.target.push_str(target);
    }

    pub fn updater(&self) -> SpinnerUpdater {
        SpinnerUpdater {
            state: Arc::clone(&self.state),
        }
    }

    pub async fn finish(mut self, final_line: &str) {
        {
            let mut guard = self.state.lock().unwrap();
            guard.running = false;
        }
        if let Some(h) = self.handle.take() {
            h.abort();
        }
        if self.is_tty {
            let mut out = stdout();
            let _ = write!(out, "\r\x1b[2K{final_line}\n\x1b[?25h");
            let _ = out.flush();
        } else if !final_line.is_empty() {
            println!("{final_line}");
        }
    }
}

pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.2}s", d.as_secs_f64())
    }
}
