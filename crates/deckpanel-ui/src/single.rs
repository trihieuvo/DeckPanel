//! Single-instance guard using a unix socket in `XDG_RUNTIME_DIR`.

use std::{
    fs,
    io::{self, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

pub const SOCKET_FILE: &str = "deckpanel-ui.sock";

pub enum Acquired {
    Primary {
        listener: UnixListener,
        path: PathBuf,
    },
    Secondary,
}

pub fn socket_path_from_env() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(SOCKET_FILE),
        _ => std::env::temp_dir().join(SOCKET_FILE),
    }
}

/// Tries to become the running instance, or asks the existing one to close and exit.
pub fn acquire(path: &Path) -> io::Result<Acquired> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    match UnixStream::connect(path) {
        Ok(mut stream) => {
            let _ = stream.write_all(b"toggle\n");
            let _ = stream.flush();
            Ok(Acquired::Secondary)
        }
        Err(_) => {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            match UnixListener::bind(path) {
                Ok(listener) => Ok(Acquired::Primary {
                    listener,
                    path: path.to_path_buf(),
                }),
                Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                    // Another instance won a race between our connect and bind.
                    if let Ok(mut stream) = UnixStream::connect(path) {
                        let _ = stream.write_all(b"toggle\n");
                        let _ = stream.flush();
                        Ok(Acquired::Secondary)
                    } else {
                        Err(err)
                    }
                }
                Err(err) => Err(err),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Read,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_socket(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "deckpanel-ui-test-{name}-{}-{nonce}.sock",
            std::process::id()
        ))
    }

    #[test]
    fn second_instance_notifies_first_and_exits() {
        let path = temp_socket("toggle");
        let first = match acquire(&path).unwrap() {
            Acquired::Primary { listener, path } => (listener, path),
            Acquired::Secondary => panic!("first acquire must be primary"),
        };
        let second = acquire(&path).unwrap();
        assert!(matches!(second, Acquired::Secondary));

        let (mut stream, _) = first.0.accept().unwrap();
        let mut buf = [0u8; 16];
        let n = stream.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"toggle\n");
        drop(first);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn stale_socket_is_replaced() {
        let path = temp_socket("stale");
        drop(UnixListener::bind(&path).unwrap());
        // The socket file stays behind after the listener is dropped.
        assert!(path.exists());
        let acquired = acquire(&path).unwrap();
        assert!(matches!(acquired, Acquired::Primary { .. }));
        let _ = fs::remove_file(&path);
    }
}
