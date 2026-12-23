//! Shared RAII disposable test fixture for unit tests inside `kineti-cli`.
use crate::store;
#[cfg(unix)]
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(crate) struct TestFixture(pub PathBuf);

impl TestFixture {
    fn in_bucket(bucket: &str, short_id: bool) -> Self {
        let nonce = store::nonce().unwrap();
        let name = if short_id { &nonce[..12] } else { &nonce };
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.kineti")
            .join(bucket)
            .join(name);
        fs::create_dir_all(&path).unwrap();
        Self(crate::platform::child_path(&path.canonicalize().unwrap()).into_owned())
    }

    pub(crate) fn new() -> Self {
        Self::in_bucket("native-gate-tests", false)
    }

    pub(crate) fn with_kineti_dir() -> Self {
        let fx = Self::new();
        fs::create_dir_all(fx.0.join(".kineti")).unwrap();
        fx
    }

    #[cfg(unix)]
    pub(crate) fn with_state(goal: &str) -> Self {
        let fx = Self::with_kineti_dir();
        store::write(
            &fx.0.join(".kineti/state.json"),
            &json!({
                "version": 1,
                "root_goal": goal,
                "stage": 1,
                "gates": { "spec": "pending", "security": "pending" }
            }),
        )
        .unwrap();
        fx
    }

    pub(crate) fn with_runner_dir() -> Self {
        let fx = Self::in_bucket("runner-tests", true);
        fs::create_dir_all(fx.0.join(".kineti")).unwrap();
        fx
    }

    pub(crate) fn write(&self, rel: &str, content: &str) {
        let full = self.0.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub(crate) fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&[
            "-c",
            "user.name=Kineti Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            message,
        ]);
        self.git(&["rev-parse", "HEAD"])
    }
}

impl std::ops::Deref for TestFixture {
    type Target = Path;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TestFixture {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
