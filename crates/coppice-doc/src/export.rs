//! The reference project export (F8; spec §3.3): a new project file whose
//! includes point back at the trees where they are, written as the
//! reference writes an exported project.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path};

use crate::project::{Project, ProjectDiagnostic, written_form};
use crate::reference::{
    MODELS_COMMENT, ReferenceOptions, StampChange, Style, WriteMode, check_model, escape_into,
    stamp_order, uncovered, write_model, write_open, write_parts,
};
use crate::tree::{Diagnostic, DiagnosticKind, NodeModel};
use crate::{Document, Element, Node};

/// An exported project file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    /// The new project file's bytes.
    pub text: String,
    /// What the export changed that the reference would have announced in
    /// a prompt: a raised version stamp, in the project file, and each
    /// model the V3 importer created, in the tree file that uses it.
    pub notes: Vec<ProjectDiagnostic>,
    /// The `ID`s of the models written into the model block, sorted.
    pub models: Vec<String>,
}

/// A project file (spec §3.3 rule 1).
const PROJECT_STYLE: Style = Style {
    step: 4,
    wrap: false,
};

/// The path of `to` relative to the directory `from`, both canonical,
/// written with `/`. `None` when the two do not share a root
/// (another drive), or a segment is not UTF-8.
fn relative(from: &Path, to: &Path) -> Option<String> {
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    let root = |c: &[Component]| {
        c.iter()
            .take_while(|c| !matches!(c, Component::Normal(_)))
            .count()
    };
    let (rf, rt) = (root(&from), root(&to));
    if rf != rt || from[..rf] != to[..rt] {
        return None;
    }
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    for c in &to[common..] {
        parts.push(c.as_os_str().to_str()?);
    }
    if common == to.len() {
        return None;
    }
    Some(parts.join("/"))
}

/// One include of the project file, as the export would write it.
struct Placed {
    /// The canonical path of the file it loaded.
    resolved: String,
    /// The path written, relative to the destination.
    written: String,
    /// The path in the source project file.
    source: String,
}

/// A sort key for one include-order rule.
type OrderKey<'a> = &'a dyn Fn(&Placed) -> (usize, String);

/// Leading `..` segments of a relative path.
fn depth(path: &str) -> usize {
    path.split('/').take_while(|s| *s == "..").count()
}

/// A natural-order key: each run of digits becomes `0`, its length (four
/// digits) and its value without leading zeros, so runs compare by value
/// while a digit still compares with any other character as in byte
/// order (`0`–`9` are contiguous). The length takes twenty digits, so no
/// run a `usize` can count overflows it.
fn natural(path: &str) -> String {
    let mut out = String::new();
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            let mut run = String::from(c);
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                run.push(d);
            }
            let value = run.trim_start_matches('0');
            out.push_str(&format!("0{:020}{value}", value.len()));
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether the source path is plain, read from its text: absolute, or a
/// run of leading `..` segments then names, with no `.` or empty segment
/// and no `..` after a name. The text is split on `/` (and on `\\` where
/// that is a separator), not through [`Path::components`], which drops
/// `.` and empty segments.
fn plain(source: &str) -> bool {
    let absolute = Path::new(source).is_absolute();
    let mut segments: Vec<&str> = source.split(std::path::is_separator).collect();
    if absolute {
        // The root's own empty segment, or a Windows prefix such as `C:`.
        segments.remove(0);
    }
    let mut named = false;
    segments.iter().all(|s| match *s {
        "" | "." => false,
        ".." => !named,
        _ => {
            named = true;
            true
        }
    })
}

/// Whether every include-order rule spec §3.3 rule 4 checks, none of them
/// tying two includes, orders
/// `includes`, sorted on the resolved path, the same way: ascending on
/// the resolved path; on the written path, byte for byte, ASCII case
/// folded, and with digit runs compared by value; on the written path
/// with includes absolute in the source last; on the written path with
/// more leading `..` segments last; and on the (plain) source path with
/// paths leaving the project's directory last.
fn settled(includes: &[Placed]) -> bool {
    let resolved: Vec<&str> = includes.iter().map(|i| i.written.as_str()).collect();
    let by = |key: OrderKey| {
        let mut v: Vec<&Placed> = includes.iter().collect();
        v.sort_by_key(|i| key(i));
        v.into_iter()
            .map(|i| i.written.as_str())
            .collect::<Vec<_>>()
    };
    let absolute = |i: &Placed| Path::new(&i.source).is_absolute();
    let leaves = |i: &Placed| {
        absolute(i) || Path::new(&i.source).components().next() == Some(Component::ParentDir)
    };
    let rules: [OrderKey; 6] = [
        &|i| (0, i.written.clone()),
        &|i| (0, i.written.to_ascii_lowercase()),
        &|i| (0, natural(&i.written)),
        &|i| (usize::from(absolute(i)), i.written.clone()),
        &|i| (depth(&i.written), i.written.clone()),
        &|i| (usize::from(leaves(i)), i.source.clone()),
    ];
    // A rule under which two includes tie has no order for them: the
    // folded and numeric comparisons tie where byte order does not.
    let ties = |key: fn(&str) -> String| {
        let mut keys: Vec<String> = includes.iter().map(|i| key(&i.written)).collect();
        keys.sort();
        keys.windows(2).any(|w| w[0] == w[1])
    };
    rules.iter().all(|rule| by(rule) == resolved)
        && !ties(|w| w.to_ascii_lowercase())
        && !ties(natural)
}

impl Project {
    /// The project file the reference writes when this project is
    /// exported into `directory` (spec §3.3): the project file only, its
    /// includes rewritten relative to `directory` and pointing back at the
    /// files they resolved to, in ascending order of those files' paths
    /// where that order is settled (spec §3.3 rule 4),
    /// with the project file's own models, and in V3 mode the models the
    /// importer creates for the project's trees.
    ///
    /// Refuses, as spec §3.3 lists: any project diagnostic; any tree file
    /// the reference writer would refuse to save (§3.7); a model declared
    /// only in a tree file; and what the record does not cover in the
    /// project file itself. Nothing is written: the caller writes the text.
    ///
    /// `directory` is taken as canonical, as [`std::fs::canonicalize`]
    /// gives it; the includes are written from there to each included
    /// file's [`crate::ProjectDocument::canonical_path`].
    ///
    /// # Panics
    ///
    /// If `directory` is not absolute, or has a `.` or `..` segment.
    pub fn export_reference(
        &self,
        directory: &Path,
        options: &ReferenceOptions,
    ) -> Result<Exported, Vec<ProjectDiagnostic>> {
        assert!(
            directory.is_absolute()
                && directory
                    .components()
                    .all(|c| !matches!(c, Component::CurDir | Component::ParentDir)),
            "the export directory must be absolute, without . or .. segments"
        );
        let documents = self.documents();
        let mut refusals: Vec<ProjectDiagnostic> = self.diagnostics();
        let mut notes: Vec<ProjectDiagnostic> = Vec::new();
        let at = |document: usize, diagnostic: Diagnostic| ProjectDiagnostic {
            document,
            diagnostic,
        };

        let project = &documents[0];
        let declared: BTreeMap<String, NodeModel> = {
            let mut m = BTreeMap::new();
            for model in project.tree.models() {
                m.entry(model.id.clone()).or_insert(model);
            }
            m
        };

        // Every tree file must pass a reference save of its own, and in V3
        // mode gives the importer's models (spec §3.3, §3.5).
        let models = self.models();
        let mut origin: HashMap<String, usize> = HashMap::new();
        for (i, d) in documents.iter().enumerate() {
            for m in d.tree.models() {
                origin.entry(m.id).or_insert(i);
            }
        }
        let mut created: BTreeMap<String, (usize, NodeModel)> = BTreeMap::new();
        for (i, d) in documents.iter().enumerate().skip(1) {
            for m in d.tree.models() {
                if !declared.contains_key(&m.id) {
                    refusals.push(at(
                        i,
                        uncovered(
                            m.offset,
                            format!(
                                "model {}, declared in a tree file and not in the project file; whether an export lists it is not in the record",
                                m.id
                            ),
                        ),
                    ));
                }
            }
            match write_parts(&d.tree, &models, options) {
                Err(r) => {
                    refusals.extend(r.tree.into_iter().map(|diagnostic| at(i, diagnostic)));
                    refusals.extend(r.models.into_iter().map(|(id, diagnostic)| {
                        at(origin.get(&id).copied().unwrap_or(i), diagnostic)
                    }));
                }
                Ok(w) => {
                    for m in w.created {
                        match created.get(&m.id) {
                            None => {
                                if let Some(note) = w.notes.iter().find(|n| {
                                    n.kind == DiagnosticKind::ModelCreated && n.offset == m.offset
                                }) {
                                    notes.push(at(i, note.clone()));
                                }
                                created.insert(m.id.clone(), (i, m));
                            }
                            Some((first, other)) if written_form(other) != written_form(&m) => {
                                refusals.push(at(
                                    i,
                                    uncovered(
                                        m.offset,
                                        format!(
                                            "the importer's model for {}, which {} gives other ports (spec §7, O-17 h)",
                                            m.id,
                                            documents[*first].path.display()
                                        ),
                                    ),
                                ));
                            }
                            Some(_) => {}
                        }
                    }
                }
            }
        }

        // The project file itself.
        let tree = &project.tree;
        let doc = tree.document();
        let root = doc.root_element();
        let mut here: Vec<Diagnostic> = Vec::new();
        for node in doc.nodes() {
            match node {
                Node::DocType(s) => here.push(uncovered(s.start, "a DOCTYPE".to_owned())),
                // A processing instruction is refused by `check_content`.
                Node::ByteOrderMark(s) => {
                    here.push(uncovered(s.start, "a byte-order mark".to_owned()));
                }
                _ => {}
            }
        }
        check_content(doc, &doc.nodes().iter().collect::<Vec<_>>(), &mut here);
        let mut project_name = None;
        for a in &root.attributes {
            match a.name.as_str() {
                "BTCPP_format" | "BTCPP_version" => {}
                "project_name" => project_name = Some(a.value.as_str()),
                _ => here.push(uncovered(
                    a.name_span.start,
                    format!("the root attribute {} (spec §7, O-17 c)", a.name),
                )),
            }
        }
        if project_name.is_none() {
            here.push(uncovered(
                root.span.start,
                "a project file without a project_name".to_owned(),
            ));
        }
        let format = root.attribute("BTCPP_format");
        match (options.mode, format) {
            (_, None) => {} // MissingFormat is already a diagnostic.
            (WriteMode::V4, Some("4")) | (WriteMode::V3, Some("3")) => {}
            (_, Some(f)) => here.push(uncovered(
                root.span.start,
                format!("BTCPP_format=\"{f}\" in {:?} mode", options.mode),
            )),
        }
        let mut stamp = None;
        let version = root.attribute("BTCPP_version");
        match options.mode {
            WriteMode::V3 => {
                if version.is_some() {
                    here.push(uncovered(
                        root.span.start,
                        "a BTCPP_version stamp in V3 mode".to_owned(),
                    ));
                }
            }
            WriteMode::V4 => match stamp_order(version, &options.target) {
                Ok(StampChange::Added | StampChange::Kept) => stamp = Some(options.target.clone()),
                Ok(StampChange::Raised(from)) => {
                    notes.push(at(
                        0,
                        Diagnostic {
                            kind: DiagnosticKind::StampRaised,
                            offset: root.span.start,
                            message: format!(
                                "BTCPP_version {from} is written as the target {}",
                                options.target
                            ),
                        },
                    ));
                    stamp = Some(options.target.clone());
                }
                Err((kind, message)) => here.push(Diagnostic {
                    kind,
                    offset: root.span.start,
                    message,
                }),
            },
        }
        for child in root.child_elements() {
            match child.name.as_str() {
                "include" => {
                    for a in &child.attributes {
                        if a.name != "path" {
                            here.push(uncovered(
                                a.name_span.start,
                                format!("the <include> attribute {}", a.name),
                            ));
                        }
                    }
                    if child.child_elements().next().is_some() {
                        here.push(uncovered(
                            child.span.start,
                            "an <include> with child elements".to_owned(),
                        ));
                    }
                }
                "TreeNodesModel" => {
                    for a in &child.attributes {
                        here.push(uncovered(
                            a.name_span.start,
                            format!("the <TreeNodesModel> attribute {}", a.name),
                        ));
                    }
                }
                other => here.push(uncovered(
                    child.span.start,
                    format!("a <{other}> element in a project file"),
                )),
            }
        }
        for m in declared.values() {
            check_model(m, &mut here);
            if m.kind == crate::tree::ModelKind::SubTree {
                here.push(uncovered(
                    m.offset,
                    format!(
                        "the SubTree model {} in a project file's block (spec §7, O-17 f)",
                        m.id
                    ),
                ));
            }
        }

        // Includes (rules 3, 4). Each is written as the path from the
        // destination to the file the loader opened for it, by its
        // canonical identity, so the new project includes the file this
        // export checked. The loader reached an include of the project
        // file at its directory joined with the written path; an include
        // with no document of its own there reached a file already loaded
        // by another path: one file included twice, unless loading it
        // failed, which is already a diagnostic.
        let base = project.path.parent().unwrap_or(&project.path);
        let mut seen: HashSet<usize> = HashSet::new();
        let mut includes: Vec<Placed> = Vec::new();
        for include in tree.includes() {
            if include.path.is_empty() || include.ros_pkg.is_some() {
                continue; // Already a diagnostic, or refused above.
            }
            let failed = refusals
                .iter()
                .any(|p| p.document == 0 && p.diagnostic.offset == include.offset);
            if failed {
                continue;
            }
            if !plain(&include.path) {
                here.push(uncovered(
                    include.offset,
                    format!(
                        "the include path {}, with a . segment or a .. after a name, whose place in the order is not in the record",
                        include.path
                    ),
                ));
                continue;
            }
            let reached = base.join(&include.path);
            let Some(index) = documents.iter().position(|d| d.path == reached) else {
                here.push(uncovered(
                    include.offset,
                    format!(
                        "a second include of {}: the project already includes that file by another path",
                        reached.display()
                    ),
                ));
                continue;
            };
            let resolved = &documents[index].canonical_path;
            if !seen.insert(index) {
                here.push(uncovered(
                    include.offset,
                    format!("a second include of {}", resolved.display()),
                ));
                continue;
            }
            match (resolved.to_str(), relative(directory, resolved)) {
                (Some(key), Some(path)) => {
                    includes.push(Placed {
                        resolved: key.to_owned(),
                        written: path,
                        source: include.path.clone(),
                    });
                }
                _ => here.push(uncovered(
                    include.offset,
                    format!(
                        "an include of {}, which cannot be written relative to {}",
                        resolved.display(),
                        directory.display()
                    ),
                )),
            }
        }
        // Rule 4: the record does not settle the order. Write it only where
        // every rule that fits the record gives the same one.
        includes.sort_by(|a, b| a.resolved.cmp(&b.resolved));
        if !settled(&includes) {
            here.push(uncovered(
                root.span.start,
                "an include order the record does not settle: the rules that fit the record order these includes differently (spec §3.3 rule 4)".to_owned(),
            ));
        }

        refusals.extend(here.into_iter().map(|d| at(0, d)));
        if !refusals.is_empty() {
            refusals.sort_by_key(|p| (p.document, p.diagnostic.offset));
            refusals.dedup();
            return Err(refusals);
        }

        let mut out = String::new();
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let mut root_attrs: Vec<(&str, String)> = Vec::new();
        if let Some(f) = format {
            root_attrs.push(("BTCPP_format", f.to_owned()));
        }
        if let Some(v) = stamp {
            root_attrs.push(("BTCPP_version", v));
        }
        if let Some(name) = project_name {
            root_attrs.push(("project_name", name.to_owned()));
        }
        write_open(&mut out, 0, "root", &root_attrs, true, false);
        for include in &includes {
            out.push_str("    <include path=\"");
            escape_into(&mut out, &include.written);
            out.push_str("\"/>\n");
        }
        out.push_str("    ");
        out.push_str(MODELS_COMMENT);
        out.push('\n');
        let mut block: BTreeMap<&str, &NodeModel> =
            declared.iter().map(|(k, m)| (k.as_str(), m)).collect();
        for (id, (_, m)) in &created {
            block.entry(id.as_str()).or_insert(m);
        }
        if block.is_empty() {
            out.push_str("    <TreeNodesModel/>\n");
        } else {
            out.push_str("    <TreeNodesModel>\n");
            for m in block.values() {
                write_model(&mut out, 8, m, PROJECT_STYLE);
            }
            out.push_str("    </TreeNodesModel>\n");
        }
        out.push_str("</root>\n");
        // As in the tree writer: refuse rather than return output that is
        // not well-formed.
        if let Err(e) = Document::parse(out.as_bytes()) {
            return Err(vec![at(
                0,
                uncovered(
                    0,
                    format!("the written output is not well-formed ({e}); not written"),
                ),
            )]);
        }
        notes.sort_by_key(|p| (p.document, p.diagnostic.offset));
        Ok(Exported {
            text: out,
            models: block.keys().map(|k| (*k).to_owned()).collect(),
            notes,
        })
    }
}

/// Refuse, anywhere in the project file, what the record does not show in
/// one: a comment other than the reference's own (§3.2 rule 4), CDATA, a
/// processing instruction, and a tab or line break in an attribute value;
/// and text outside an element, above the model entries (their own text
/// is the model check's, §3.7).
fn check_content(doc: &Document, top: &[&Node], here: &mut Vec<Diagnostic>) {
    let mut stack: Vec<(&Node, bool)> = top.iter().map(|n| (*n, true)).collect();
    while let Some((node, text_counts)) = stack.pop() {
        match node {
            Node::Element(e) => {
                check_values(e, here);
                // The model entries' own text is the model check's.
                let entries = e.name == "TreeNodesModel";
                stack.extend(e.children.iter().map(|c| {
                    (
                        c,
                        text_counts && !(entries && matches!(c, Node::Element(_))),
                    )
                }));
            }
            Node::Comment(s) if &doc.source()[s.clone()] != MODELS_COMMENT => {
                here.push(uncovered(s.start, "a comment in a project file".to_owned()));
            }
            Node::CData(s) => here.push(uncovered(s.start, "CDATA".to_owned())),
            Node::ProcessingInstruction(s) => {
                here.push(uncovered(s.start, "a processing instruction".to_owned()));
            }
            Node::Text(s) if text_counts && !doc.text(s).trim().is_empty() => {
                here.push(uncovered(s.start, "text outside a node".to_owned()));
            }
            _ => {}
        }
    }
}

fn check_values(e: &Element, here: &mut Vec<Diagnostic>) {
    for a in &e.attributes {
        if a.value.contains(['\t', '\n', '\r']) {
            here.push(uncovered(
                a.value_span.start,
                "a tab or line break in an attribute value".to_owned(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        let r = |a: &str, b: &str| relative(Path::new(a), Path::new(b));
        assert_eq!(r("/x/out", "/x/in/a.xml").as_deref(), Some("../in/a.xml"));
        assert_eq!(r("/x/in", "/x/in/sub/a.xml").as_deref(), Some("sub/a.xml"));
        assert_eq!(r("/x/a/b", "/y/c.xml").as_deref(), Some("../../../y/c.xml"));
        assert_eq!(r("/x", "/x"), None);
    }
}
