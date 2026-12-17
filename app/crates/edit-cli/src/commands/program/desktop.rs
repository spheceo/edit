//! Linux's Turn on action belongs to the CLI that spawned Chrome. Only
//! that process can ask its still-live child to exit without trusting a PID
//! read from a possibly stale lock file. The socket exists for one child.
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

struct Control {
    listener: UnixListener,
    path: PathBuf,
}

impl Control {
    fn bind(profile: &Path, port: u16, pid: u32) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let path = profile.join(format!(".notifications-{port}-{pid}"));
        let listener = UnixListener::bind(&path)?;
        let control = Self { listener, path };
        std::fs::set_permissions(&control.path, std::fs::Permissions::from_mode(0o600))?;
        Ok(control)
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn matches_profile(profile: &Path, pid: u32, lock: &Path, argv: &[u8]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let mut arg = b"--user-data-dir=".to_vec();
    arg.extend(profile.as_os_str().as_bytes());
    let hostname = super::hostname();
    !hostname.is_empty()
        && lock == Path::new(&format!("{hostname}-{pid}"))
        && argv.split(|&b| b == 0).any(|value| value == arg)
}

fn owns(profile: &Path, child: &mut Child) -> bool {
    let pid = child.id();
    let Ok(lock) = std::fs::read_link(profile.join("SingletonLock")) else {
        return false;
    };
    let Ok(argv) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    matches_profile(profile, pid, &lock, &argv) && matches!(child.try_wait(), Ok(None))
}

async fn receive(stream: &mut UnixStream) -> io::Result<Option<String>> {
    // SAFETY: geteuid has no preconditions.
    if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Ok(None);
    }
    let mut path = String::new();
    stream.take(4097).read_to_string(&mut path).await?;
    let valid = path.len() <= 4096
        && path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.chars().any(char::is_control);
    Ok(valid.then_some(path))
}

async fn reopen(profile: &Path, child: &mut Child, mut stream: UnixStream) -> Option<String> {
    let path = tokio::time::timeout(Duration::from_secs(1), receive(&mut stream))
        .await
        .ok()?
        .ok()??;
    let pid = i32::try_from(child.id()).ok().filter(|id| *id > 1)?;
    if !owns(profile, child) {
        return None;
    }
    stream.write_all(b"1").await.ok()?;
    drop(stream);
    // Let the page get its reply before its window closes.
    tokio::time::sleep(Duration::from_millis(350)).await;
    if !owns(profile, child) {
        return None;
    }
    // SAFETY: this positive PID is our live, unreaped child. No other code
    // waits on it, so even an exit here cannot recycle the PID under us.
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return None;
    }
    // Chrome flushes preferences on graceful exit. Never escalate or touch
    // a running profile if it declines to close.
    for _ in 0..150 {
        if child.try_wait().ok()?.is_some() {
            return Some(path);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

pub(super) async fn run(
    program: &str,
    args: &[String],
    home: &str,
    port: u16,
) -> io::Result<ExitStatus> {
    let profile = Path::new(home).join("window");
    let mut args = args.to_owned();
    loop {
        let mut child = Command::new(program)
            .args(&args)
            .stdin(Stdio::null())
            .spawn()?;
        let Ok(control) = Control::bind(&profile, port, child.id()) else {
            return child.wait();
        };
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            tokio::select! {
                ()=tokio::time::sleep(Duration::from_millis(500))=>{},
                next=control.listener.accept()=>{
                    let Ok((stream,_))=next else{return child.wait()};
                    let Some(path)=reopen(&profile,&mut child,stream).await else{continue};
                    super::set_notifications(home,port,true);
                    if let Some(url)=args.iter_mut().find(|arg|arg.starts_with("--app=")){
                        *url=format!("--app=http://edit.localhost:{port}{path}");
                    }
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_locks_and_sibling_profiles_never_count_as_our_window() {
        let profile = Path::new("/tmp/test/window");
        let lock = PathBuf::from(format!("{}-321", super::super::hostname()));
        let args = b"chrome\0--user-data-dir=/tmp/test/window\0";
        assert!(matches_profile(profile, 321, &lock, args));
        assert!(!matches_profile(profile, 123, &lock, args));
        assert!(!matches_profile(
            profile,
            321,
            &lock,
            b"--user-data-dir=/tmp/test/window2\0"
        ));
    }

    #[tokio::test]
    async fn reopen_only_accepts_paths_from_this_user() {
        let dir = tempfile::tempdir().unwrap();
        let control = Control::bind(dir.path(), 7700, 32).unwrap();
        for path in [
            "/p/film",
            "//other.test/",
            "/\\other",
            "https://example.org/",
            "/p/a\n",
        ] {
            let mut sender = UnixStream::connect(&control.path).await.unwrap();
            sender.write_all(path.as_bytes()).await.unwrap();
            sender.shutdown().await.unwrap();
            let (mut stream, _) = control.listener.accept().await.unwrap();
            assert_eq!(
                receive(&mut stream).await.unwrap().is_some(),
                path == "/p/film"
            );
        }
        let socket = control.path.clone();
        drop(control);
        assert!(!socket.exists());
    }

    #[test]
    fn permission_respects_blocks_running_profiles_and_unreadable_files() {
        use super::super::{allow_notifications, hostname, set_notifications};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().unwrap();
        let profile = dir.path().join("window");
        let file = profile.join("Default/Preferences");
        let settings =
            || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap();
        let setting="/profile/content_settings/exceptions/notifications/http:~1~1edit.localhost:7700,*/setting";
        allow_notifications(home, 7700);
        let mut prefs = settings();
        assert_eq!(prefs.pointer(setting), Some(&serde_json::json!(1)));
        *prefs.pointer_mut(setting).unwrap() = serde_json::json!(2);
        prefs
            .as_object_mut()
            .unwrap()
            .insert("browser".into(), serde_json::json!("keep"));
        std::fs::write(&file, prefs.to_string()).unwrap();
        allow_notifications(home, 7700);
        assert_eq!(settings(), prefs);
        let lock = profile.join("SingletonLock");
        std::os::unix::fs::symlink(format!("{}-{}", hostname(), std::process::id()), &lock)
            .unwrap();
        set_notifications(home, 7700, true);
        assert_eq!(settings(), prefs);
        std::fs::remove_file(lock).unwrap();
        set_notifications(home, 7700, true);
        assert_eq!(settings().pointer(setting), Some(&serde_json::json!(1)));
        assert_eq!(
            settings().pointer("/browser"),
            Some(&serde_json::json!("keep"))
        );
        std::fs::write(&file, "broken").unwrap();
        set_notifications(home, 7700, true);
        assert_eq!(std::fs::read_to_string(file).unwrap(), "broken");
    }
}
