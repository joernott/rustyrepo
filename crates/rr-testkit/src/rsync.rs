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
        let errlog = std::fs::File::create(dir.path().join("stderr"))?;
        let mut child = Command::new("rsync")
            .arg("--daemon")
            .arg("--no-detach")
            .arg(format!("--config={}", conf_path.display()))
            .arg(format!("--port={port}"))
            .arg("--address=127.0.0.1")
            // A socket on stdin would make rsync run in inetd mode.
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(errlog)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut tries = 0;
        let mut last_err;
        loop {
            tries += 1;
            match std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(1)) {
                Ok(_) => break,
                Err(e) => last_err = Some(e),
            }
            let exited = child.try_wait()?;
            if Instant::now() > deadline || exited.is_some() {
                let _ = child.kill();
                let err = std::fs::read_to_string(dir.path().join("stderr")).unwrap_or_default();
                let log = std::fs::read_to_string(dir.path().join("rsyncd.log")).unwrap_or_default();
                return Err(std::io::Error::other(format!(
                    "rsync daemon did not start (tries {tries}, exit {exited:?}, connect {last_err:?}): {err} {log}"
                )));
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
