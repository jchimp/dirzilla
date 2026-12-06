//! Shared test fixtures. Only built for tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::model::{Node, Tree};
use crate::scanner::ScanResult;

/// Deterministic size on disk: 4 KB clusters.
pub fn fixed_cluster(len: u64) -> u64 {
    len.div_ceil(4096) * 4096
}

/// Write the known tree on disk under `parent` and return the `root` folder path:
///
/// ```text
/// root/
///   big/      a.bin 3000, b.txt 100
///   many/     f0..f9.txt 10 bytes each
///   empty/
///   top.dat   500
/// ```
pub fn make_disk_tree(parent: &Path) -> PathBuf {
    let root = parent.join("root");
    fs::create_dir_all(root.join("big")).unwrap();
    fs::create_dir(root.join("many")).unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    fs::write(root.join("big").join("a.bin"), vec![b'x'; 3000]).unwrap();
    fs::write(root.join("big").join("b.txt"), vec![b'x'; 100]).unwrap();
    for i in 0..10 {
        fs::write(root.join("many").join(format!("f{i}.txt")), vec![b'x'; 10]).unwrap();
    }
    fs::write(root.join("top.dat"), vec![b'x'; 500]).unwrap();
    root
}

fn file(name: &str, len: u64) -> Node {
    Node {
        name: name.into(),
        size: len,
        disk_size: fixed_cluster(len),
        files: 1,
        ..Node::default()
    }
}

fn dir(name: &str) -> Node {
    Node {
        name: name.into(),
        is_dir: true,
        ..Node::default()
    }
}

/// The same tree as [`make_disk_tree`], built in memory with [`fixed_cluster`] sizes and
/// rolled up. The root is named after a made-up absolute path.
pub fn sample_tree() -> ScanResult {
    let root_name = if cfg!(windows) {
        r"C:\data\root"
    } else {
        "/data/root"
    };
    let mut t = Tree::new(root_name);
    let big = t.add_child(Tree::ROOT, dir("big"));
    t.add_child(big, file("a.bin", 3000));
    t.add_child(big, file("b.txt", 100));
    let many = t.add_child(Tree::ROOT, dir("many"));
    for i in 0..10 {
        t.add_child(many, file(&format!("f{i}.txt"), 10));
    }
    t.add_child(Tree::ROOT, dir("empty"));
    t.add_child(Tree::ROOT, file("top.dat", 500));
    t.rollup();
    ScanResult {
        tree: t,
        errors: 0,
        elapsed: Duration::from_millis(1000),
    }
}
