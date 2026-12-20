//! Runs an unprivileged rsync daemon for tests.

use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct RsyncDaemon {
    pub port: u16,
    child: Child,
    _dir: tempfile::TempDir,
}

impl RsyncDaemon {
    /// Serves `root` as module `repo`. With `auth`, the module requires
    /// that user and password.
    pub fn start(root: &Path, auth: Option<(&str, &str)>) -> std::io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut conf = format!(
            "use chroot = no\npid file = {pid}\nlog file = {log}\n\
             [repo]\npath = {root}\nread only = yes\nlist = yes\n",
            pid = dir.path().join("rsyncd.pid").display(),
            log = dir.path().join("rsyncd.log").display(),
            root = root.display(),
        );
        if let Some((user, pass)) = auth {
            let secrets = dir.path().join("secrets");
            std::fs::write(&secrets, format!("{user}:{pass}\n"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600))?;
            }
            conf.push_str(&format!("auth users = {user}\nsecrets file = {}\n", secrets.display()));
        }
        let conf_path = dir.path().join("rsyncd.conf");
        std::fs::write(&conf_path, conf)?;
        let child = Command::new("rsync")
            .arg("--daemon")
            .arg("--no-detach")
            .arg(format!("--config={}", conf_path.display()))
            .arg(format!("--port={port}"))
            .arg("--address=127.0.0.1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return Err(std::io::Error::other("rsync daemon did not start"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Self { port, child, _dir: dir })
    }

    /// URL of the module, with trailing slash.
    pub fn url(&self) -> String {
        format!("rsync://127.0.0.1:{}/repo/", self.port)
    }
}

impl Drop for RsyncDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_with_auth() {
        if !crate::have_program("rsync") {
            eprintln!("rsync not installed, skipping");
            return;
        }
        let d = RsyncDaemon::start(&crate::fixture("rpm/v1"), Some(("acme", "pw"))).unwrap();
        let out = tempfile::tempdir().unwrap();
        let pwfile = out.path().join("pw");
        std::fs::write(&pwfile, "pw\n").unwrap();
        std::fs::set_permissions(&pwfile, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let url = d.url().replace("rsync://", "rsync://acme@");
        let st = Command::new("rsync")
            .args(["-r", "--password-file"])
            .arg(&pwfile)
            .arg(format!("{url}repodata/"))
            .arg(out.path().join("md"))
            .status()
            .unwrap();
        assert!(st.success());
        assert!(out.path().join("md/repomd.xml").exists());
        std::fs::write(&pwfile, "wrong\n").unwrap();
        let st = Command::new("rsync")
            .args(["-r", "--password-file"])
            .arg(&pwfile)
            .arg(format!("{url}repodata/"))
            .arg(out.path().join("md2"))
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!st.success());
    }
}
