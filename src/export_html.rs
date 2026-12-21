//! Self-contained HTML report: tree table + treemap, no network needed to view.
//!
//! Compact node encoding shared with `assets/report_template.html`:
//! `[name, disk, apparent, files, dirs, kind, children?]`.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::model::{NodeId, Tree, format_count};
use crate::scanner::ScanResult;

pub const DEFAULT_MAX_NODES: usize = 50_000;

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_DIR_ERROR: u8 = 2;
pub const KIND_FOLDED: u8 = 3;

const TEMPLATE: &str = include_str!("../assets/report_template.html");
const TITLE_MARK: &str = "__DIRSTAT_TITLE__";
const DATA_MARK: &str = "__DIRSTAT_DATA__";

/// Build the full report as an HTML string. Only the `max_nodes` largest items (by size on
/// disk) are kept; the rest of each folder folds into one `<N smaller items>` entry.
pub fn render_html(result: &ScanResult, max_nodes: usize) -> String {
    let tree = &result.tree;
    let picked = select_nodes(tree, max_nodes);

    let mut data = String::from("{\"root\":");
    encode(tree, &picked, &mut data);
    let generated = jiff::ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S");
    let elapsed = (result.elapsed.as_secs_f64() * 100.0).round() / 100.0;
    // serde_json prints whole floats as "1.0", the same as Python's json for a float.
    let elapsed = serde_json::to_string(&elapsed).expect("finite float");
    let _ = write!(
        data,
        ",\"generated\":\"{generated}\",\"errors\":{},\"elapsed\":{elapsed},\"maxNodes\":{max_nodes}}}",
        result.errors
    );
    // Inside a <script> block "</script" ends it early, and "<!--<script" hides the real end
    // tag. "\u003c" is the same character to JSON, and "<" only occurs inside its strings.
    let payload = data.replace('<', "\\u003c");
    let title = escape_html(&tree.get(Tree::ROOT).name);

    // Fill each placeholder once, at its place in the template, so a file name that contains
    // the other placeholder's text is never substituted.
    let mut out = String::with_capacity(TEMPLATE.len() + payload.len() + title.len());
    let mut rest = TEMPLATE;
    loop {
        let next = [(TITLE_MARK, title.as_str()), (DATA_MARK, payload.as_str())]
            .into_iter()
            .filter_map(|(mark, text)| rest.find(mark).map(|i| (i, mark, text)))
            .min_by_key(|&(i, _, _)| i);
        let Some((i, mark, text)) = next else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..i]);
        out.push_str(text);
        rest = &rest[i + mark.len()..];
    }
}

/// Write the report to `out` and return the absolute path written.
pub fn export_html(result: &ScanResult, out: &Path, max_nodes: usize) -> std::io::Result<PathBuf> {
    let out = std::path::absolute(out)?;
    std::fs::write(&out, render_html(result, max_nodes))?;
    Ok(out)
}

/// Pick the `max_nodes` largest nodes (by size on disk) reachable from the root, indexed by
/// [`NodeId`].
///
/// A node is only picked after its parent, so the result is always a connected tree. Without
/// a budget a full-drive report would be hundreds of MB.
pub(crate) fn select_nodes(tree: &Tree, max_nodes: usize) -> Vec<bool> {
    let mut picked = vec![false; tree.len()];
    let mut count = 0;
    // The counter breaks ties so equal sizes come out in push order, as in the Python version.
    let mut heap = BinaryHeap::new();
    heap.push((tree.get(Tree::ROOT).disk_size, Reverse(0u64), Tree::ROOT));
    let mut counter = 1u64;
    while count < max_nodes {
        let Some((_, _, id)) = heap.pop() else { break };
        picked[id as usize] = true;
        count += 1;
        for &c in &tree.get(id).children {
            heap.push((tree.get(c).disk_size, Reverse(counter), c));
            counter += 1;
        }
    }
    picked
}

/// Totals of the unpicked children of one folder.
#[derive(Default)]
struct Folded {
    count: u64,
    disk: u64,
    apparent: u64,
    files: u64,
    dirs: u64,
}

/// A folder whose children array is open in the output.
struct Frame {
    id: NodeId,
    next_child: usize,
    wrote_child: bool,
    folded: Folded,
}

/// Write the JSON for the root and its picked descendants into `out`.
///
/// Uses an explicit stack, not recursion: a path can be thousands of folders deep and
/// recursion would overflow the thread stack. The root is always written, even when
/// `max_nodes` is 0, so the report always has a root.
fn encode(tree: &Tree, picked: &[bool], out: &mut String) {
    let mut stack = Vec::new();
    if let Some(frame) = open_node(tree, Tree::ROOT, out) {
        stack.push(frame);
    }
    while let Some(top) = stack.last_mut() {
        let children = &tree.get(top.id).children;
        let mut entered = None;
        while top.next_child < children.len() {
            let c = children[top.next_child];
            top.next_child += 1;
            if picked[c as usize] {
                if top.wrote_child {
                    out.push(',');
                }
                top.wrote_child = true;
                if let Some(frame) = open_node(tree, c, out) {
                    entered = Some(frame);
                    break;
                }
            } else {
                let n = tree.get(c);
                let f = &mut top.folded;
                f.count += 1;
                f.disk += n.disk_size;
                f.apparent += n.size;
                f.files += n.files;
                if n.is_dir {
                    f.dirs += 1 + n.dirs;
                }
            }
        }
        if let Some(frame) = entered {
            stack.push(frame);
            continue;
        }
        let f = &top.folded;
        if f.count > 0 {
            if top.wrote_child {
                out.push(',');
            }
            push_str(out, &format!("<{} smaller items>", format_count(f.count)));
            let _ = write!(
                out,
                ",{},{},{},{},{KIND_FOLDED}]",
                f.disk, f.apparent, f.files, f.dirs
            );
        }
        out.push_str("]]");
        stack.pop();
    }
}

/// Write node `id`. A file is written whole and gives `None`; a folder is left with its
/// children array open and gives the frame that will close it.
fn open_node(tree: &Tree, id: NodeId, out: &mut String) -> Option<Frame> {
    let n = tree.get(id);
    push_str(out, &n.name);
    if !n.is_dir {
        let _ = write!(
            out,
            ",{},{},{},0,{KIND_FILE}]",
            n.disk_size, n.size, n.files
        );
        return None;
    }
    let kind = if n.error.is_some() {
        KIND_DIR_ERROR
    } else {
        KIND_DIR
    };
    let _ = write!(
        out,
        ",{},{},{},{},{kind},[",
        n.disk_size, n.size, n.files, n.dirs
    );
    Some(Frame {
        id,
        next_child: 0,
        wrote_child: false,
        folded: Folded::default(),
    })
}

/// Open a node array and write `s` as its first element, a JSON string.
fn push_str(out: &mut String, s: &str) {
    out.push('[');
    // serde_json keeps non-ASCII as raw UTF-8, like Python's ensure_ascii=False.
    out.push_str(&serde_json::to_string(s).expect("string always serializes"));
}

/// Escape text for HTML like Python's `html.escape` with `quote=True`.
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Node;
    use crate::testutil::sample_tree;
    use serde_json::Value;

    /// The JSON inside the data script block.
    fn payload(html: &str) -> Value {
        let start = r#"<script id="data" type="application/json">"#;
        let i = html.find(start).expect("data block") + start.len();
        let len = html[i..].find("</script>").expect("end of data block");
        serde_json::from_str(&html[i..i + len]).expect("valid JSON")
    }

    fn kids(node: &Value) -> &Vec<Value> {
        node[6].as_array().expect("folder has children")
    }

    #[test]
    fn full_report() {
        let dir = tempfile::tempdir().unwrap();
        let out = export_html(
            &sample_tree(),
            &dir.path().join("r.html"),
            DEFAULT_MAX_NODES,
        )
        .unwrap();
        let html = std::fs::read_to_string(&out).unwrap();
        assert!(!html.contains("__DIRSTAT_"));
        let data = payload(&html);
        let root = &data["root"];
        assert_eq!(root[3], 13);
        let mut names: Vec<&str> = kids(root).iter().map(|c| c[0].as_str().unwrap()).collect();
        names.sort_unstable();
        assert_eq!(names, ["big", "empty", "many", "top.dat"]);
        assert_eq!(data["errors"], 0);
        assert_eq!(data["elapsed"], 1.0);
        assert_eq!(data["maxNodes"], DEFAULT_MAX_NODES);
        let generated = data["generated"].as_str().unwrap();
        assert_eq!(generated.len(), "YYYY-MM-DDTHH:MM:SS".len());
    }

    #[test]
    fn budget_folds_small_items() {
        // root + 'many' + 'big' + 2 more: the rest must fold, totals must still add up.
        let data = payload(&render_html(&sample_tree(), 5));
        let root = &data["root"];

        let mut total = 0;
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            match n.get(6) {
                Some(c) => stack.extend(c.as_array().unwrap()),
                None => total += n[3].as_u64().unwrap(),
            }
        }
        assert_eq!(total, 13);

        let is_folded = |c: &Value| c[5] == KIND_FOLDED;
        let folded_here = kids(root).iter().any(is_folded);
        let folded_below = kids(root)
            .iter()
            .any(|c| c.get(6).is_some() && kids(c).iter().any(is_folded));
        assert!(folded_here || folded_below);
    }

    #[test]
    fn folded_entry_label_and_totals() {
        let tree = sample_tree().tree;
        // Root and 'many' only: all ten files fold into one entry.
        let many = tree.find_child_dir(Tree::ROOT, "many").unwrap();
        let mut picked = vec![false; tree.len()];
        picked[Tree::ROOT as usize] = true;
        picked[many as usize] = true;
        let mut out = String::new();
        encode(&tree, &picked, &mut out);
        let root: Value = serde_json::from_str(&out).unwrap();
        let many = &kids(&root)[0];
        assert_eq!(many[0], "many");
        assert_eq!(kids(many).len(), 1);
        assert_eq!(
            kids(many)[0],
            serde_json::json!(["<10 smaller items>", 40960, 100, 10, 0, KIND_FOLDED])
        );
        // At root: big, empty and top.dat fold; two folders count as 1 + their dirs each.
        let rest = &kids(&root)[1];
        assert_eq!(rest[0], "<3 smaller items>");
        assert_eq!(rest[3], 3);
        assert_eq!(rest[4], 2);
    }

    #[test]
    fn select_nodes_is_connected() {
        let tree = sample_tree().tree;
        let picked = select_nodes(&tree, 4);
        assert_eq!(picked.iter().filter(|&&p| p).count(), 4);
        for id in 1..tree.len() as NodeId {
            if picked[id as usize] {
                let parent = tree.get(id).parent.unwrap();
                assert!(picked[parent as usize]);
            }
        }
    }

    #[test]
    fn select_nodes_ties_keep_push_order() {
        let tree = sample_tree().tree;
        // Picks root, 'many' (40 KB), 'big' (8 KB). Then top.dat and every file below 'many'
        // and 'big' tie at 4 KB; top.dat was pushed first (with the root's children), so it
        // wins the fourth place.
        let picked = select_nodes(&tree, 4);
        let top = tree_child(&tree, "top.dat");
        assert!(picked[top as usize]);
        let many = tree.find_child_dir(Tree::ROOT, "many").unwrap();
        assert!(tree.get(many).children.iter().all(|&c| !picked[c as usize]));
    }

    #[test]
    fn script_breakout_is_escaped() {
        let mut res = sample_tree();
        let top = tree_child(&res.tree, "top.dat");
        res.tree.get_mut(top).name = "</script><img src=x onerror=alert(1)>".into();
        let html = render_html(&res, DEFAULT_MAX_NODES);
        // Only the two real closing tags.
        assert_eq!(html.matches("</script>").count(), 2);
        let data = payload(&html);
        let name = kids(&data["root"])
            .iter()
            .map(|c| c[0].as_str().unwrap())
            .find(|n| n.starts_with('<'))
            .unwrap();
        assert!(name.starts_with("</script>"));
    }

    #[test]
    fn script_comment_is_escaped() {
        let mut res = sample_tree();
        let top = tree_child(&res.tree, "top.dat");
        res.tree.get_mut(top).name = "<!--<script>".into();
        let html = render_html(&res, DEFAULT_MAX_NODES);
        assert!(!html.contains("<!--<script"));
        let data = payload(&html);
        assert!(kids(&data["root"]).iter().any(|c| c[0] == "<!--<script>"));
    }

    #[test]
    fn title_is_escaped() {
        let mut res = sample_tree();
        res.tree.get_mut(Tree::ROOT).name = r#"a&b<c>"d'e __DIRSTAT_DATA__"#.into();
        let html = render_html(&res, DEFAULT_MAX_NODES);
        assert!(
            html.contains(
                "<title>dirzilla: a&amp;b&lt;c&gt;&quot;d&#x27;e __DIRSTAT_DATA__</title>"
            )
        );
        assert_eq!(payload(&html)["root"][0], r#"a&b<c>"d'e __DIRSTAT_DATA__"#);
    }

    #[test]
    fn non_ascii_names_stay_raw() {
        let mut res = sample_tree();
        let top = tree_child(&res.tree, "top.dat");
        res.tree.get_mut(top).name = "café.dat".into();
        let html = render_html(&res, DEFAULT_MAX_NODES);
        assert!(html.contains("\"café.dat\""));
    }

    #[test]
    fn deep_tree_does_not_overflow() {
        const DEPTH: usize = 100_000;
        let mut tree = Tree::new("/deep");
        let mut parent = Tree::ROOT;
        for _ in 0..DEPTH {
            let node = Node {
                name: "d".into(),
                is_dir: true,
                ..Node::default()
            };
            parent = tree.add_child(parent, node);
        }
        tree.add_child(
            parent,
            Node {
                name: "f".into(),
                size: 1,
                disk_size: 4096,
                files: 1,
                ..Node::default()
            },
        );
        tree.rollup();
        let res = ScanResult {
            tree,
            errors: 0,
            elapsed: std::time::Duration::ZERO,
        };
        // Run on a small stack so a recursive writer would fail here, not only on big trees.
        let html = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || render_html(&res, usize::MAX))
            .unwrap()
            .join()
            .expect("render on a small stack");
        // serde_json refuses nesting past 128, so check the shape by counting instead.
        assert_eq!(html.matches("[\"d\",").count(), DEPTH);
        assert!(html.contains("[\"f\",4096,1,1,0,0]"));
        let closers = format!("{}{}", "]]".repeat(DEPTH + 1), ",\"generated\"");
        assert!(html.contains(&closers));
    }

    fn tree_child(tree: &Tree, name: &str) -> NodeId {
        *tree
            .get(Tree::ROOT)
            .children
            .iter()
            .find(|&&c| &*tree.get(c).name == name)
            .unwrap()
    }
}
