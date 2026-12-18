//! Tree model for scan results.
//!
//! All nodes live in one `Vec` and point at each other by index. A full drive scan holds one
//! node per file, so this keeps memory low and avoids reference-counted parent pointers.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Index of a node in a [`Tree`].
pub type NodeId = u32;

/// What the views sort and measure by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Disk,
    Apparent,
    Count,
}

impl Metric {
    /// Human-readable name, also used as a column header.
    pub fn label(self) -> &'static str {
        match self {
            Metric::Disk => "Size on disk",
            Metric::Apparent => "Apparent size",
            Metric::Count => "File count",
        }
    }

    /// The metric after this one, wrapping around.
    pub fn next(self) -> Metric {
        match self {
            Metric::Disk => Metric::Apparent,
            Metric::Apparent => Metric::Count,
            Metric::Count => Metric::Disk,
        }
    }

    /// The number a node is measured by under this metric.
    pub fn value(self, node: &Node) -> u64 {
        match self {
            Metric::Disk => node.disk_size,
            Metric::Apparent => node.size,
            Metric::Count => node.files,
        }
    }
}

/// A file or folder. Folder totals include everything below it.
///
/// A file node has `files == 1` so the Count metric works the same for files and folders.
/// Symlinks and junctions are file nodes with every number at 0.
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub name: Box<str>,
    pub is_dir: bool,
    /// Apparent size in bytes.
    pub size: u64,
    pub disk_size: u64,
    pub files: u64,
    /// Folders below this one, at any depth.
    pub dirs: u64,
    pub children: Vec<NodeId>,
    /// Set when the folder could not be read; its totals are then partial.
    pub error: Option<Box<str>>,
    /// Set for a folder on another file system that the scan did not enter (`-x`). Its totals
    /// are 0, which says nothing about what it holds.
    pub other_fs: bool,
    pub parent: Option<NodeId>,
}

/// Scan tree. Node 0 is the root; its name is the full root path.
///
/// Invariant: a child always has a larger id than its parent, so [`Tree::rollup`] can sum in
/// one reverse pass.
#[derive(Debug, Clone)]
pub struct Tree {
    nodes: Vec<Node>,
    /// The real name of each node whose name is not valid Unicode. [`Node::name`] is text and
    /// shows U+FFFD in place of the bad parts, so it cannot name the file. Very few nodes
    /// need this, so it is a side table and not a field of every node.
    raw_names: HashMap<NodeId, OsString>,
}

impl Tree {
    /// New tree with only a root folder named `root_name` (the full root path).
    pub fn new(root_name: &str) -> Tree {
        Tree {
            nodes: vec![Node {
                name: root_name.into(),
                is_dir: true,
                ..Node::default()
            }],
            raw_names: HashMap::new(),
        }
    }

    pub const ROOT: NodeId = 0;

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn get(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn get_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id as usize]
    }

    /// Record the real name of `id`, for a name that [`Node::name`] cannot hold exactly.
    pub fn set_raw_name(&mut self, id: NodeId, name: OsString) {
        self.raw_names.insert(id, name);
    }

    /// The name of `id` as the file system has it. For the root this is the full root path.
    pub fn os_name(&self, id: NodeId) -> &OsStr {
        match self.raw_names.get(&id) {
            Some(raw) => raw,
            None => OsStr::new(&*self.get(id).name),
        }
    }

    /// Add a node under `parent` and return its id. Totals are not updated; call
    /// [`Tree::rollup`] once the tree is complete.
    pub fn add_child(&mut self, parent: NodeId, node: Node) -> NodeId {
        let id = NodeId::try_from(self.nodes.len()).expect("more than u32::MAX nodes");
        self.nodes.push(Node {
            parent: Some(parent),
            ..node
        });
        self.nodes[parent as usize].children.push(id);
        id
    }

    /// Fill in folder totals from their children. Folder totals must start at 0.
    pub fn rollup(&mut self) {
        for i in (0..self.nodes.len()).rev() {
            if !self.nodes[i].is_dir {
                continue;
            }
            let (mut size, mut disk, mut files, mut dirs) = (0, 0, 0, 0);
            for &c in &self.nodes[i].children {
                let c = &self.nodes[c as usize];
                size += c.size;
                disk += c.disk_size;
                files += c.files;
                if c.is_dir {
                    dirs += 1 + c.dirs;
                }
            }
            let n = &mut self.nodes[i];
            n.size = size;
            n.disk_size = disk;
            n.files = files;
            n.dirs = dirs;
        }
    }

    /// Take `id` and everything below it out of the tree, and subtract its totals from every
    /// folder above it. Returns false, and changes nothing, for the root or a node already
    /// removed.
    ///
    /// The nodes stay in the `Vec` but nothing points at them any more. Removing them would
    /// shift every later id.
    pub fn remove(&mut self, id: NodeId) -> bool {
        let Some(parent) = self.get(id).parent else {
            return false;
        };
        let Some(pos) = self.get(parent).children.iter().position(|&c| c == id) else {
            return false;
        };
        self.get_mut(parent).children.remove(pos);
        let n = self.get(id);
        let (size, disk, files) = (n.size, n.disk_size, n.files);
        let dirs = if n.is_dir { 1 + n.dirs } else { 0 };
        let mut cur = Some(parent);
        while let Some(i) = cur {
            let a = self.get_mut(i);
            a.size -= size;
            a.disk_size -= disk;
            a.files -= files;
            a.dirs -= dirs;
            cur = a.parent;
        }
        true
    }

    /// True when `id` is `ancestor` or lies below it.
    pub fn is_within(&self, id: NodeId, ancestor: NodeId) -> bool {
        let mut cur = Some(id);
        while let Some(i) = cur {
            if i == ancestor {
                return true;
            }
            cur = self.get(i).parent;
        }
        false
    }

    /// `id` or the first node below it that the scan did not enter because it is on another
    /// file system.
    pub fn find_other_fs(&self, id: NodeId) -> Option<NodeId> {
        // A stack, not recursion: a path can be thousands of folders deep.
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            let n = self.get(i);
            if n.other_fs {
                return Some(i);
            }
            stack.extend(n.children.iter().filter(|&&c| self.get(c).is_dir));
        }
        None
    }

    /// Full path, built from the parent chain with the real names ([`Tree::os_name`]).
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = Some(id);
        while let Some(i) = cur {
            parts.push(self.os_name(i));
            cur = self.get(i).parent;
        }
        parts.iter().rev().collect()
    }

    /// Child ids sorted largest first under `metric`; ties fall back to name, case ignored.
    pub fn sorted_children(&self, id: NodeId, metric: Metric) -> Vec<NodeId> {
        let mut kids = self.get(id).children.clone();
        kids.sort_by_cached_key(|&c| {
            let n = self.get(c);
            (Reverse(metric.value(n)), n.name.to_lowercase())
        });
        kids
    }

    /// Names from below the root down to `id`, as text for display. Empty for the root.
    pub fn names(&self, id: NodeId) -> Vec<String> {
        let mut names = Vec::new();
        let mut cur = id;
        while let Some(parent) = self.get(cur).parent {
            names.push(self.get(cur).name.to_string());
            cur = parent;
        }
        names.reverse();
        names
    }

    /// Real names from below the root down to `id`: the key that finds the same item again in
    /// another scan. Empty for the root.
    pub fn os_names(&self, id: NodeId) -> Vec<OsString> {
        let mut names = Vec::new();
        let mut cur = id;
        while let Some(parent) = self.get(cur).parent {
            names.push(self.os_name(cur).to_owned());
            cur = parent;
        }
        names.reverse();
        names
    }

    /// The node reached by walking `names` (real names) down from the root, if every step
    /// exists.
    pub fn find_names<S: AsRef<OsStr>>(&self, names: &[S]) -> Option<NodeId> {
        let mut id = Tree::ROOT;
        for name in names {
            id = self
                .get(id)
                .children
                .iter()
                .copied()
                .find(|&c| self.os_name(c) == name.as_ref())?;
        }
        Some(id)
    }

    /// Child folder of `id` with the real name `name`, if any.
    pub fn find_child_dir(&self, id: NodeId, name: impl AsRef<OsStr>) -> Option<NodeId> {
        let name = name.as_ref();
        self.get(id)
            .children
            .iter()
            .copied()
            .find(|&c| self.get(c).is_dir && self.os_name(c) == name)
    }
}

/// Human-readable size with 1024 steps and Explorer-style unit names (KB = 1024 bytes).
pub fn format_size(num: u64) -> String {
    if num < 1024 {
        return format!("{num} B");
    }
    let mut size = num as f64;
    for unit in ["KB", "MB", "GB", "TB"] {
        size /= 1024.0;
        if size < 1024.0 {
            return format!("{size:.1} {unit}");
        }
    }
    format!("{:.1} PB", size / 1024.0)
}

/// Integer with comma thousands separators.
pub fn format_count(num: u64) -> String {
    let digits = num.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::sample_tree;

    #[test]
    fn format_size_matches_python() {
        let cases = [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1536, "1.5 KB"),
            (5 * 1024u64.pow(3), "5.0 GB"),
            (3 * 1024u64.pow(5), "3.0 PB"),
            (2048 * 1024u64.pow(5), "2048.0 PB"),
        ];
        for (n, text) in cases {
            assert_eq!(format_size(n), text);
        }
    }

    #[test]
    fn format_count_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1234567), "1,234,567");
    }

    #[test]
    fn metric_cycles() {
        assert_eq!(Metric::Disk.next(), Metric::Apparent);
        assert_eq!(Metric::Apparent.next(), Metric::Count);
        assert_eq!(Metric::Count.next(), Metric::Disk);
    }

    #[test]
    fn rollup_totals() {
        let tree = sample_tree().tree;
        let root = tree.get(Tree::ROOT);
        assert_eq!(root.size, 3000 + 100 + 100 + 500);
        assert_eq!(root.files, 13);
        assert_eq!(root.dirs, 3);
        assert_eq!(root.disk_size, 13 * 4096);
    }

    #[test]
    fn sorting_by_metric() {
        let tree = sample_tree().tree;
        let names = |m| -> Vec<String> {
            tree.sorted_children(Tree::ROOT, m)
                .iter()
                .map(|&c| tree.get(c).name.to_string())
                .collect()
        };
        assert_eq!(names(Metric::Apparent)[..2], ["big", "top.dat"]);
        assert_eq!(names(Metric::Count)[0], "many");
        assert_eq!(names(Metric::Disk)[0], "many");
        // Ties fall back to name: 'empty' (0) sorts after everything else.
        assert_eq!(names(Metric::Disk).last().unwrap(), "empty");
    }

    #[test]
    fn remove_file_updates_ancestors() {
        let mut tree = sample_tree().tree;
        let big = tree.find_child_dir(Tree::ROOT, "big").unwrap();
        let a = tree.get(big).children[0];
        assert!(tree.remove(a));
        assert_eq!(tree.get(big).children.len(), 1);
        assert_eq!(tree.get(big).size, 100);
        assert_eq!(tree.get(big).files, 1);
        let root = tree.get(Tree::ROOT);
        assert_eq!(root.size, 100 + 100 + 500);
        assert_eq!(root.files, 12);
        assert_eq!(root.disk_size, 12 * 4096);
        assert_eq!(root.dirs, 3);
        // A second remove of the same node is refused.
        assert!(!tree.remove(a));
        assert_eq!(tree.get(Tree::ROOT).files, 12);
    }

    #[test]
    fn remove_folder_and_root() {
        let mut tree = sample_tree().tree;
        let many = tree.find_child_dir(Tree::ROOT, "many").unwrap();
        let f0 = tree.get(many).children[0];
        assert!(tree.is_within(f0, many));
        assert!(!tree.is_within(many, f0));
        assert!(tree.remove(many));
        let root = tree.get(Tree::ROOT);
        assert_eq!(root.files, 3);
        assert_eq!(root.dirs, 2);
        assert_eq!(root.size, 3600);
        assert!(tree.find_child_dir(Tree::ROOT, "many").is_none());
        assert!(!tree.remove(Tree::ROOT));
    }

    #[test]
    fn find_other_fs_looks_below() {
        let dir = |name: &str| Node {
            name: name.into(),
            is_dir: true,
            ..Node::default()
        };
        let mut t = Tree::new("/r");
        let a = t.add_child(Tree::ROOT, dir("a"));
        let b = t.add_child(a, dir("b"));
        let mount = t.add_child(
            b,
            Node {
                other_fs: true,
                ..dir("mnt")
            },
        );
        let c = t.add_child(Tree::ROOT, dir("c"));
        assert_eq!(t.find_other_fs(Tree::ROOT), Some(mount));
        assert_eq!(t.find_other_fs(a), Some(mount));
        assert_eq!(t.find_other_fs(mount), Some(mount));
        assert_eq!(t.find_other_fs(c), None);
    }

    #[test]
    fn names_round_trip() {
        let tree = sample_tree().tree;
        let big = tree.find_child_dir(Tree::ROOT, "big").unwrap();
        let b = tree.get(big).children[1];
        assert_eq!(tree.names(b), ["big", "b.txt"]);
        assert_eq!(tree.find_names(&tree.names(b)), Some(b));
        assert_eq!(tree.find_names::<&str>(&[]), Some(Tree::ROOT));
        assert_eq!(tree.find_names(&["big", "nope"]), None);
    }

    #[test]
    fn raw_name_is_the_real_one() {
        let mut tree = sample_tree().tree;
        let big = tree.find_child_dir(Tree::ROOT, "big").unwrap();
        let a = tree.get(big).children[0];
        // What a scan stores for a name that is not valid Unicode: text for show, and the
        // real name on the side.
        tree.get_mut(big).name = "b\u{fffd}g".into();
        tree.set_raw_name(big, OsString::from("real"));
        assert_eq!(tree.names(a), ["b\u{fffd}g", "a.bin"]);
        assert_eq!(tree.os_names(a), ["real", "a.bin"]);
        let root = PathBuf::from(&*tree.get(Tree::ROOT).name);
        assert_eq!(tree.path(a), root.join("real").join("a.bin"));
        assert_eq!(tree.find_names(&tree.os_names(a)), Some(a));
        assert_eq!(tree.find_child_dir(Tree::ROOT, "real"), Some(big));
        // The text is not a key: another file could really have that name.
        assert_eq!(tree.find_child_dir(Tree::ROOT, "b\u{fffd}g"), None);
        assert_eq!(tree.find_names(&tree.names(a)), None);
    }

    #[test]
    fn path_from_parent_chain() {
        let tree = sample_tree().tree;
        let big = tree.find_child_dir(Tree::ROOT, "big").unwrap();
        let a = tree.get(big).children[0];
        let expected = PathBuf::from(&*tree.get(Tree::ROOT).name)
            .join("big")
            .join("a.bin");
        assert_eq!(tree.path(a), expected);
    }
}
