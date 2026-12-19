// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A sandbox that fills its disk. It needs an engine whose volumes have project quotas, and gVisor; the `sandbox-docker`
//! workflow makes one. On another engine there is nothing to fill: the backend has said that it holds no limit.

use krishiv_platform_sandbox_backend::SandboxBackend as _;
use krishiv_platform_sandbox_conformance::{self as suite, Harness as _};
use krishiv_sandbox_protocol::End;

use crate::{Docker, Result, ended};

/// The disk size of the sandbox: little enough to fill at once, and more than its own records need.
const DISK: u64 = 64 << 20;

/// Ends with the number of the first case that is not as it has to be.
const SCRIPT: &str = r#"
import errno, fcntl, os, struct, sys
LIMIT = int(os.environ["LIMIT"])
HOME = os.environ["HOME"]
CHUNK = b"x" * (1 << 20)

def fill(f):
    """Writes until the disk is full, and gives the bytes that fitted; `None` when it never gets full."""
    done = 0
    while done < 4 * LIMIT:
        try:
            done += os.write(f, CHUNK)
            os.fsync(f)
        except OSError as e:
            if e.errno in (errno.ENOSPC, errno.EDQUOT): return done
            raise
    return None

def new(name): return os.open(os.path.join(HOME, name), os.O_RDWR | os.O_CREAT, 0o600)

# The owner of a file may move it to another project, and so out of the quota: FS_IOC_FSGETXATTR and FS_IOC_FSSETXATTR.
moved = new("moved")
try:
    now = bytearray(fcntl.ioctl(moved, 0x801c581f, bytes(28)))
    struct.pack_into("=I", now, 12, 0)
    fcntl.ioctl(moved, 0x401c5820, bytes(now))
    sys.exit(11)
except OSError:
    pass

first = new("first")
size = fill(first)
if size is None: sys.exit(12)
if not LIMIT // 2 <= size <= LIMIT: sys.exit(13)

# A file without a name still counts for as long as it is open.
os.unlink(os.path.join(HOME, "first"))
second = new("second")
size = fill(second)
if size is None or size > LIMIT // 8: sys.exit(14)

# Its space comes back once it is closed.
os.close(first)
size = fill(second)
if size is None or size < LIMIT // 2: sys.exit(15)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandbox_cannot_write_more_than_its_disk_size() -> Result {
    let Some(mut docker) = Docker::new().await? else {
        return Ok(());
    };
    docker.config.probe_image = Some(docker.probe_image());
    let got = filled(&docker).await;
    docker.clear().await?;
    got
}

async fn filled(docker: &Docker) -> Result {
    let backend = docker.open().await?;
    if let Some(why) = backend.disk_limit() {
        if docker.gvisor {
            return Err(format!("this engine has to hold the disk size: {why}").into());
        }
        eprintln!("note: {why}, so this test checks nothing");
        return Ok(());
    }
    let mut spec = docker.task(r#"exec python3 -c "$SCRIPT""#);
    spec.size.disk_bytes = DISK;
    spec.env.insert("SCRIPT".to_owned(), SCRIPT.to_owned());
    spec.env.insert("LIMIT".to_owned(), DISK.to_string());
    let sandbox = backend.create(&spec).await?;
    suite::claim(docker, &sandbox.channel, &spec).await?;
    suite::finish(docker, &sandbox.channel, &spec).await?;
    // The record of the end is on the same disk, so it has to survive a full one.
    let seen = ended(&backend, &sandbox).await?;
    assert_eq!(seen.end, Some(End::Exited(0)));
    Ok(())
}
