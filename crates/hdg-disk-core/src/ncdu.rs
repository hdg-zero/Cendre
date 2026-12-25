//! Export JSON au format `ncdu` v1 (`[1, 0, métadonnées, racine]`).

use std::io::{BufWriter, Write};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::tree::{ChildrenIter, FileKind, NodeId, ScanTree};

/// En-tête d'une entrée. ncdu additionne lui-même les tailles : ce sont celles de l'entrée seule.
#[derive(Serialize)]
struct Entry<'a> {
    name: &'a str,
    asize: u64,
    dsize: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    notreg: bool,
}

/// Exporte un `ScanTree` au format JSON ncdu v1, au fil du parcours.
pub fn export_ncdu_json<W: Write>(tree: &ScanTree, writer: W) -> Result<()> {
    write_tree(tree, BufWriter::new(writer)).context("écriture JSON ncdu")
}

fn write_tree<W: Write>(tree: &ScanTree, mut out: W) -> Result<()> {
    let meta = json!({
        "progname": "hdg-disk",
        "progver": env!("CARGO_PKG_VERSION"),
        "timestamp": tree.scanned_at,
    });
    write!(out, "[1,0,{meta},[")?;
    write_entry(
        tree,
        NodeId::ROOT,
        &tree.root_path.to_string_lossy(),
        &mut out,
    )?;

    // Une pile explicite : la profondeur d'une arborescence n'est pas bornée.
    let mut open_dirs: Vec<ChildrenIter<'_>> = vec![tree.children(NodeId::ROOT)];
    while let Some(children) = open_dirs.last_mut() {
        let Some(id) = children.next() else {
            out.write_all(b"]")?;
            open_dirs.pop();
            continue;
        };
        out.write_all(b",\n")?;
        let is_dir = tree.nodes[id.0 as usize].kind == FileKind::Directory;
        if is_dir {
            out.write_all(b"[")?;
        }
        write_entry(
            tree,
            id,
            &String::from_utf8_lossy(tree.node_name_bytes(id)),
            &mut out,
        )?;
        if is_dir {
            open_dirs.push(tree.children(id));
        }
    }
    out.write_all(b"]\n")?;
    out.flush()?;
    Ok(())
}

fn write_entry<W: Write>(tree: &ScanTree, id: NodeId, name: &str, out: &mut W) -> Result<()> {
    let (dsize, asize) = tree.own_size(id);
    let kind = tree.get(id).map_or(FileKind::Directory, |node| node.kind);
    let entry = Entry {
        name,
        asize,
        dsize,
        notreg: matches!(kind, FileKind::Symlink | FileKind::Other),
    };
    serde_json::to_writer(out, &entry)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn export_gives_each_entry_its_own_size() {
        let mut tree = ScanTree::new(PathBuf::from("/data"));
        tree.scanned_at = 10;
        let root = tree.add_root(4096, 100, 10);
        let sub = tree.add_child(root, b"sub", FileKind::Directory, 4096, 50, 10);
        tree.add_child(sub, b"a \"b\".bin", FileKind::File, 8192, 5000, 10);
        tree.add_child(root, b"link", FileKind::Symlink, 0, 3, 10);
        tree.aggregate_bottom_up();

        let mut buf = Vec::new();
        export_ncdu_json(&tree, &mut buf).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&buf).unwrap();

        assert_eq!(doc[2]["timestamp"], 10);
        assert_eq!(
            doc[3],
            json!([
                {"name": "/data", "asize": 100, "dsize": 4096},
                {"name": "link", "asize": 3, "dsize": 0, "notreg": true},
                [
                    {"name": "sub", "asize": 50, "dsize": 4096},
                    {"name": "a \"b\".bin", "asize": 5000, "dsize": 8192},
                ],
            ])
        );
    }
}
