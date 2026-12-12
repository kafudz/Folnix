//! Integration smoke test: spawn the real binary, confirm a window
//! session starts (IPC socket appears, process stays alive), then stop
//! it. Skipped when there is no display (headless CI), since GTK cannot
//! initialise there.

use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn has_display() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

struct TestApp {
    child: Child,
    root: PathBuf,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn spawns_real_window() {
    if !has_display() {
        eprintln!("skipping window smoke test: no DISPLAY/WAYLAND_DISPLAY");
        return;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "pcmanfm-rs-window-smoke-{}-{stamp}",
        std::process::id()
    ));
    let runtime = root.join("runtime");
    let work = root.join("work");
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("hello.txt"), b"hello").unwrap();

    let bin = env!("CARGO_BIN_EXE_pcmanfm-rs");
    let child = Command::new(bin)
        .arg(&work)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("HOME", root.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn pcmanfm-rs");
    let mut app = TestApp { child, root };

    // The instance should stay alive and create its IPC socket in the
    // private runtime dir. Poll briefly instead of sleeping a fixed time.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = app.child.try_wait().expect("poll child") {
            panic!("pcmanfm-rs exited early with {status} before creating its IPC socket");
        }
        let socket_ready = fs::read_dir(app.root.join("runtime"))
            .map(|mut entries| {
                entries.any(|entry| {
                    entry
                        .map(|e| e.file_name().to_string_lossy().contains("socket"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if socket_ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pcmanfm-rs did not create its IPC socket within 10s"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
