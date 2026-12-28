//! Bounded iterative directory walker replacing `walkdir` using only `std`.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{FileType, Metadata};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct WalkError {
    path: Option<PathBuf>,
    depth: usize,
    source: io::Error,
}

impl WalkError {
    fn io(path: PathBuf, depth: usize, source: io::Error) -> Self {
        Self {
            path: Some(path),
            depth,
            source,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn io_error(&self) -> Option<&io::Error> {
        Some(&self.source)
    }

    pub fn into_io_error(self) -> io::Error {
        self.source
    }
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "IO error for operation on {}: {}", path.display(), self.source),
            None => write!(f, "IO error: {}", self.source),
        }
    }
}

impl std::error::Error for WalkError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    path: PathBuf,
    file_name: OsString,
    file_type: FileType,
    depth: usize,
    follow_links: bool,
}

impl DirEntry {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn into_path(self) -> PathBuf {
        self.path
    }

    pub fn file_name(&self) -> &OsStr {
        &self.file_name
    }

    pub fn file_type(&self) -> FileType {
        self.file_type
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    pub fn metadata(&self) -> Result<Metadata, WalkError> {
        let res = if self.follow_links {
            std::fs::metadata(&self.path)
        } else {
            std::fs::symlink_metadata(&self.path)
        };
        res.map_err(|e| WalkError::io(self.path.clone(), self.depth, e))
    }
}

#[derive(Clone, Debug)]
pub struct WalkDir {
    root: PathBuf,
    min_depth: usize,
    max_depth: usize,
    follow_links: bool,
    _max_open: usize,
}

impl WalkDir {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
            min_depth: 0,
            max_depth: usize::MAX,
            follow_links: false,
            _max_open: 10,
        }
    }

    pub fn min_depth(mut self, depth: usize) -> Self {
        self.min_depth = depth;
        self
    }

    pub fn max_depth(mut self, depth: usize) -> Self {
        self.max_depth = depth;
        self
    }

    pub fn max_open(mut self, n: usize) -> Self {
        self._max_open = n.max(1);
        self
    }

    pub fn follow_links(mut self, yes: bool) -> Self {
        self.follow_links = yes;
        self
    }
}

impl IntoIterator for WalkDir {
    type Item = Result<DirEntry, WalkError>;
    type IntoIter = WalkIter;

    fn into_iter(self) -> Self::IntoIter {
        let root_meta = if self.follow_links {
            std::fs::metadata(&self.root)
        } else {
            std::fs::metadata(&self.root).or_else(|_| std::fs::symlink_metadata(&self.root))
        };

        let mut visited = HashSet::new();
        let initial = match root_meta {
            Ok(meta) => {
                if self.follow_links && meta.is_dir() {
                    if let Ok(canon) = std::fs::canonicalize(&self.root) {
                        visited.insert(canon);
                    }
                }
                let file_name = self
                    .root
                    .file_name()
                    .map(OsStr::to_os_string)
                    .unwrap_or_else(|| self.root.as_os_str().to_os_string());
                Ok(DirEntry {
                    path: self.root,
                    file_name,
                    file_type: meta.file_type(),
                    depth: 0,
                    follow_links: self.follow_links,
                })
            }
            Err(err) => Err(WalkError::io(self.root, 0, err)),
        };

        WalkIter {
            min_depth: self.min_depth,
            max_depth: self.max_depth,
            follow_links: self.follow_links,
            pending_dir: None,
            stack: vec![vec![initial]],
            visited,
        }
    }
}

pub struct WalkIter {
    min_depth: usize,
    max_depth: usize,
    follow_links: bool,
    pending_dir: Option<(PathBuf, usize)>,
    stack: Vec<Vec<Result<DirEntry, WalkError>>>,
    visited: HashSet<PathBuf>,
}

impl WalkIter {
    pub fn skip_current_dir(&mut self) {
        self.pending_dir = None;
    }

    pub fn filter_entry<P>(self, predicate: P) -> FilterEntry<P>
    where
        P: FnMut(&DirEntry) -> bool,
    {
        FilterEntry {
            inner: self,
            predicate,
        }
    }

    fn expand_pending(&mut self) {
        let Some((dir_path, depth)) = self.pending_dir.take() else {
            return;
        };
        if depth >= self.max_depth {
            return;
        }
        let child_depth = depth + 1;
        let read_dir = match std::fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(err) => {
                self.stack
                    .push(vec![Err(WalkError::io(dir_path, child_depth, err))]);
                return;
            }
        };

        let mut children = Vec::new();
        for item in read_dir {
            match item {
                Err(err) => children.push(Err(WalkError::io(dir_path.clone(), child_depth, err))),
                Ok(raw) => {
                    let path = raw.path();
                    let file_name = raw.file_name();
                    let file_type = if self.follow_links {
                        match std::fs::metadata(&path) {
                            Ok(meta) => {
                                let ft = meta.file_type();
                                if ft.is_dir() {
                                    if let Ok(canon) = std::fs::canonicalize(&path) {
                                        if !self.visited.insert(canon) {
                                            continue;
                                        }
                                    }
                                }
                                ft
                            }
                            Err(err) => {
                                children.push(Err(WalkError::io(path, child_depth, err)));
                                continue;
                            }
                        }
                    } else {
                        match raw.file_type() {
                            Ok(ft) => ft,
                            Err(err) => {
                                children.push(Err(WalkError::io(path, child_depth, err)));
                                continue;
                            }
                        }
                    };

                    children.push(Ok(DirEntry {
                        path,
                        file_name,
                        file_type,
                        depth: child_depth,
                        follow_links: self.follow_links,
                    }));
                }
            }
        }
        children.reverse();
        if !children.is_empty() {
            self.stack.push(children);
        }
    }
}

impl Iterator for WalkIter {
    type Item = Result<DirEntry, WalkError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.expand_pending();
            let top = self.stack.last_mut()?;
            match top.pop() {
                None => {
                    self.stack.pop();
                }
                Some(Err(err)) => return Some(Err(err)),
                Some(Ok(entry)) => {
                    if entry.file_type.is_dir() && entry.depth < self.max_depth {
                        self.pending_dir = Some((entry.path.clone(), entry.depth));
                    }
                    if entry.depth >= self.min_depth {
                        return Some(Ok(entry));
                    }
                }
            }
        }
    }
}

pub struct FilterEntry<P> {
    inner: WalkIter,
    predicate: P,
}

impl<P> FilterEntry<P> {
    pub fn skip_current_dir(&mut self) {
        self.inner.skip_current_dir();
    }
}

impl<P> Iterator for FilterEntry<P>
where
    P: FnMut(&DirEntry) -> bool,
{
    type Item = Result<DirEntry, WalkError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.inner.next()? {
                Ok(entry) => {
                    if (self.predicate)(&entry) {
                        return Some(Ok(entry));
                    }
                    self.inner.skip_current_dir();
                }
                Err(err) => return Some(Err(err)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "automater-std-walk-{tag}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn walks_depth_bounded_and_prunes_directories() {
        let root = temp_root("prune");
        fs::create_dir_all(root.join("keep/sub")).unwrap();
        fs::create_dir_all(root.join("skip/deep")).unwrap();
        fs::write(root.join("top.txt"), "top").unwrap();
        fs::write(root.join("keep/a.txt"), "a").unwrap();
        fs::write(root.join("keep/sub/b.txt"), "b").unwrap();
        fs::write(root.join("skip/deep/c.txt"), "c").unwrap();

        let collected: Vec<PathBuf> = WalkDir::new(&root)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| !e.file_type().is_dir() || e.file_name() != "skip")
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(DirEntry::into_path)
            .collect();

        assert!(collected.contains(&root.join("top.txt")));
        assert!(collected.contains(&root.join("keep/a.txt")));
        assert!(!collected.contains(&root.join("keep/sub/b.txt")));
        assert!(!collected.contains(&root.join("skip/deep/c.txt")));

        let mut manual = Vec::new();
        let mut iter = WalkDir::new(&root).into_iter();
        while let Some(Ok(entry)) = iter.next() {
            if entry.file_type().is_dir() && entry.file_name() == "skip" {
                iter.skip_current_dir();
                continue;
            }
            if entry.file_type().is_file() {
                manual.push(entry.into_path());
            }
        }
        assert!(manual.contains(&root.join("keep/sub/b.txt")));
        assert!(!manual.contains(&root.join("skip/deep/c.txt")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reports_error_for_missing_root() {
        let missing = std::env::temp_dir().join("automater-std-walk-does-not-exist-99999");
        let items: Vec<_> = WalkDir::new(&missing).into_iter().collect();
        assert_eq!(items.len(), 1);
        assert!(items[0].is_err());
    }

    #[cfg(unix)]
    #[test]
    fn walks_symlinked_root_when_follow_links_false() {
        let root = temp_root("symlink-root");
        let real = root.join("real");
        let nested_target = root.join("nested-target");
        fs::create_dir_all(&real).unwrap();
        fs::create_dir_all(&nested_target).unwrap();
        fs::write(real.join("direct.txt"), "ok").unwrap();
        fs::write(nested_target.join("hidden.txt"), "no").unwrap();

        let alias = root.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        std::os::unix::fs::symlink(&nested_target, real.join("sub")).unwrap();

        let files: Vec<PathBuf> = WalkDir::new(&alias)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(DirEntry::into_path)
            .collect();

        assert_eq!(files, vec![alias.join("direct.txt")]);
        let _ = fs::remove_dir_all(&root);
    }
}
