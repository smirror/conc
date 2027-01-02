use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;

use super::group::Group;
use crate::plan::Limits;

pub(crate) struct Budget {
    group: Group,
}

impl Budget {
    pub(crate) fn create(limits: &Limits) -> io::Result<Self> {
        if limits.parent.is_some() || limits.controls().count() != 3 {
            return Err(io::Error::other(
                "container requires three limits without parent override",
            ));
        }
        let group = Group::create(limits)?
            .ok_or_else(|| io::Error::other("Budget requires at least one control"))?;
        let subtree = group.0.join("cgroup.subtree_control");
        File::options()
            .write(true)
            .open(&subtree)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(b"+cpu +memory +pids")
            })
            .map_err(|e| io::Error::other(format!("{}: {e}", subtree.display())))?;
        Ok(Self { group })
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.group.0
    }

    pub(crate) fn identity(&self) -> io::Result<(u64, u64)> {
        let m = self.group.0.symlink_metadata()?;
        Ok((m.dev(), m.ino()))
    }

    pub(crate) fn retain(self) {
        self.group.retain();
    }

    pub(crate) fn close(self) -> io::Result<()> {
        let path = self.group.0.clone();
        drop(self);
        if crate::artifact::present(&path)? {
            return Err(io::Error::other("container group cleanup unconfirmed"));
        }
        Ok(())
    }
}
