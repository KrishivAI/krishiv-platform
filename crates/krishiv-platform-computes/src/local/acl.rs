// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The access lists of a member's two directories under `compute.local_users`, written as the
//! `system.posix_acl_access` extended attribute (the kernel's own format, so no `libacl` and no `setfacl`).
//!
//! - **The member's directory** `<members>/<member>`: owner (`platformd`'s user) `rwx`, the member's user named
//!   `rwx`, group none, mask `rwx`, other none.
//! - **The identity directory** `<members>/<member>.identity`: owner `rwx`, the member's user named `r-x`, group
//!   none, mask `r-x`, other none; its files are `0644` and readable by the member only through this entry.
//!
//! The owner sets both without a capability. A file system without POSIX access lists refuses the write
//! (`EOPNOTSUPP`), and the member is not created.

use std::io;
use std::os::fd::AsFd;

use rustix::fs::{XattrFlags, fgetxattr, fsetxattr};

/// The extended attribute that holds a file's access list.
pub(super) const ACCESS: &str = "system.posix_acl_access";

/// The format version of the attribute (`POSIX_ACL_XATTR_VERSION`).
const VERSION: u32 = 2;

/// `ACL_UNDEFINED_ID`: the id of every entry but the named ones.
const UNDEFINED: u32 = u32::MAX;

/// Entry tags (`ACL_USER_OBJ` ... `ACL_OTHER`).
const USER_OBJ: u16 = 0x01;
/// See [`USER_OBJ`].
const USER: u16 = 0x02;
/// See [`USER_OBJ`].
const GROUP_OBJ: u16 = 0x04;
/// See [`USER_OBJ`].
const MASK: u16 = 0x10;
/// See [`USER_OBJ`].
const OTHER: u16 = 0x20;

/// `rwx`.
pub(super) const RWX: u16 = 0o7;
/// `r-x`.
pub(super) const RX: u16 = 0o5;

/// The attribute's bytes for: owner `rwx`, `uid` named with `named`, group none, mask `named`, other none. The
/// entries are in the kernel's order (by tag), as it requires.
#[must_use]
pub(super) fn owner_and_member(uid: u32, named: u16) -> Vec<u8> {
    let entries = [
        (USER_OBJ, RWX, UNDEFINED),
        (USER, named, uid),
        (GROUP_OBJ, 0, UNDEFINED),
        (MASK, named, UNDEFINED),
        (OTHER, 0, UNDEFINED),
    ];
    let mut out = Vec::with_capacity(4 + entries.len() * 8);
    out.extend_from_slice(&VERSION.to_le_bytes());
    for (tag, perm, id) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&perm.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out
}

/// Sets the access list of the directory open at `dir` to [`owner_and_member`]`(uid, named)` and reads it back.
///
/// # Errors
/// The file system refused it, or it read back otherwise.
pub(super) fn set(dir: impl AsFd, uid: u32, named: u16) -> io::Result<()> {
    let want = owner_and_member(uid, named);
    fsetxattr(&dir, ACCESS, &want, XattrFlags::empty())?;
    let mut buf = vec![0_u8; 256];
    let n = fgetxattr(&dir, ACCESS, &mut buf[..])?;
    if buf.get(..n) == Some(&want[..]) {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{ACCESS} read back otherwise than written"
        )))
    }
}

/// Whether the access list of the directory open at `dir` is [`owner_and_member`]`(uid, named)`: what [`set`]
/// wrote, which only the directory's owner (`platformd`) can change.
///
/// # Errors
/// The attribute could not be read.
pub(super) fn is(dir: impl AsFd, uid: u32, named: u16) -> io::Result<bool> {
    let mut buf = vec![0_u8; 256];
    match fgetxattr(&dir, ACCESS, &mut buf[..]) {
        Ok(n) => Ok(buf.get(..n) == Some(&owner_and_member(uid, named)[..])),
        Err(rustix::io::Errno::NODATA) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_are_the_kernels_format() {
        let b = owner_and_member(2001, RX);
        assert_eq!(b.len(), 4 + 5 * 8);
        assert_eq!(&b[..4], &[2, 0, 0, 0]);
        // The named user: tag 2, `r-x`, uid 2001.
        assert_eq!(&b[12..20], &[2, 0, 5, 0, 0xd1, 0x07, 0, 0]);
        // Group none, then the mask `r-x`, then other none.
        assert_eq!(&b[20..24], &[4, 0, 0, 0]);
        assert_eq!(&b[28..32], &[0x10, 0, 5, 0]);
        assert_eq!(&b[36..40], &[0x20, 0, 0, 0]);
    }
}
