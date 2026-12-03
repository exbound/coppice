//! The reference project export (F8; spec §3.3): a new project file whose
//! includes point back at the trees where they are, written as the
//! reference writes an exported project.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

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

/// `path` with `.` and `..` segments removed lexically, without following
/// symbolic links (spec §3.3 rule 3). A `..` at the root stays at the
/// root.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The path of `to` relative to the directory `from`, both absolute and
/// normalized, written with `/`. `None` when the two do not share a root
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

impl Project {
    /// The project file the reference writes when this project is
    /// exported into `directory` (spec §3.3): the project file only, its
    /// includes rewritten relative to `directory` and pointing back at the
    /// files they resolved to, in ascending order of those files' paths,
    /// with the project file's own models, and in V3 mode the models the
    /// importer creates for the project's trees.
    ///
    /// Refuses, as spec §3.3 lists: any project diagnostic; any tree file
    /// the reference writer would refuse to save (§3.7); a model declared
    /// only in a tree file; and what the record does not cover in the
    /// project file itself. Nothing is written: the caller writes the text.
    ///
    /// # Panics
    ///
    /// If `directory` is not absolute.
    pub fn export_reference(
        &self,
        directory: &Path,
        options: &ReferenceOptions,
    ) -> Result<Exported, Vec<ProjectDiagnostic>> {
        assert!(
            directory.is_absolute(),
            "the export directory must be absolute"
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
                Node::ProcessingInstruction(s) => {
                    here.push(uncovered(s.start, "a processing instruction".to_owned()));
                }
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
        }

        // Includes (rules 3, 4).
        let base = project.path.parent().unwrap_or(&project.path);
        // Every file the loader reached, by the path it reached it by. An
        // include it did not load as a document of its own reached a file
        // already loaded by another path (a symbolic link): one file
        // included twice, unless loading it failed, which is already a
        // diagnostic.
        let reached: HashSet<PathBuf> = documents.iter().map(|d| normalize(&d.path)).collect();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut includes: Vec<(String, String)> = Vec::new();
        for include in tree.includes() {
            if include.path.is_empty() || include.ros_pkg.is_some() {
                continue; // Already a diagnostic, or refused above.
            }
            let resolved = normalize(&base.join(&include.path));
            let failed = refusals
                .iter()
                .any(|p| p.document == 0 && p.diagnostic.offset == include.offset);
            if !seen.insert(resolved.clone()) || (!failed && !reached.contains(&resolved)) {
                here.push(uncovered(
                    include.offset,
                    format!(
                        "a second include of {}, a file the project already includes",
                        resolved.display()
                    ),
                ));
                continue;
            }
            let key = resolved.to_str().map(str::to_owned);
            match (key, relative(&normalize(directory), &resolved)) {
                (Some(key), Some(path)) => includes.push((key, path)),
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
        includes.sort();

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
        for (_, path) in &includes {
            out.push_str("    <include path=\"");
            escape_into(&mut out, path);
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
                let below = text_counts && e.name != "TreeNodesModel";
                stack.extend(e.children.iter().map(|c| (c, below)));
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

    #[test]
    fn normalizing_is_lexical() {
        let n = |a: &str| normalize(Path::new(a));
        assert_eq!(n("/x/in/../outside.xml"), PathBuf::from("/x/outside.xml"));
        assert_eq!(n("/x/./a/./b.xml"), PathBuf::from("/x/a/b.xml"));
        assert_eq!(n("/../a.xml"), PathBuf::from("/a.xml"));
    }
}
