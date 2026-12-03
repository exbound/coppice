//! A project: a starting document and every document its includes reach
//! (spec §2.3, §2.3.1; F3), with the checks that need all of them at once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::reference::{ReferenceOptions, Written, write_parts};
use crate::tree::{
    Diagnostic, DiagnosticKind, NodeModel, NotATreeDocument, TreeDocument, model_lookup,
};
use crate::{Document, Element, Node, ParseError};

/// Where a project's files come from.
///
/// [`Disk`] reads the file system. Any other source (an in-memory set of
/// files, an archive) implements this to load a project from there.
pub trait Files {
    /// Open the file at `path`: return its canonical identity (two paths
    /// naming the same file must give the same identity) and its bytes.
    fn open(&mut self, path: &Path) -> io::Result<(PathBuf, Vec<u8>)>;
}

/// The file system: identity is [`std::fs::canonicalize`], so a symbolic
/// link and its target are the same file.
#[derive(Debug, Clone, Copy, Default)]
pub struct Disk;

impl Files for Disk {
    fn open(&mut self, path: &Path) -> io::Result<(PathBuf, Vec<u8>)> {
        let canonical = std::fs::canonicalize(path)?;
        let bytes = std::fs::read(&canonical)?;
        Ok((canonical, bytes))
    }
}

/// One loaded document of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDocument {
    /// The path the document was reached by: the starting path made
    /// absolute, or an include's path joined to its including document's
    /// directory. Nested relative includes resolve against its directory.
    pub path: PathBuf,
    /// The document's canonical identity, from [`Files::open`].
    pub canonical_path: PathBuf,
    /// The document.
    pub tree: TreeDocument,
}

/// A diagnostic in one of a project's documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDiagnostic {
    /// Index into [`Project::documents`]; the offset is into its source.
    pub document: usize,
    /// The diagnostic.
    pub diagnostic: Diagnostic,
}

/// A registered tree: the `<BehaviorTree>` a name resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectTree<'a> {
    /// The tree's `ID`.
    pub id: &'a str,
    /// Index into [`Project::documents`] of the document holding it.
    pub document: usize,
    /// The `<BehaviorTree>` element.
    pub element: &'a Element,
}

/// The starting document could not be loaded, so there is no project.
#[derive(Debug)]
pub enum LoadError {
    /// It could not be read (or the path could not be made absolute).
    Read {
        /// The path as given.
        path: PathBuf,
        /// Why.
        error: io::Error,
    },
    /// It is not well-formed XML.
    Parse {
        /// The path as given.
        path: PathBuf,
        /// Why.
        error: ParseError,
    },
    /// Its top-level element is not `<root>`.
    NotATree {
        /// The path as given.
        path: PathBuf,
        /// Why.
        error: NotATreeDocument,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Read { path, error } => write!(f, "{}: {error}", path.display()),
            LoadError::Parse { path, error } => write!(f, "{}: {error}", path.display()),
            LoadError::NotATree { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LoadError::Read { error, .. } => Some(error),
            LoadError::Parse { error, .. } => Some(error),
            LoadError::NotATree { error, .. } => Some(error),
        }
    }
}

/// What the reference writer writes for a model (spec §3.2, the model
/// block): its kind, `ID`, `editable`, and each port's direction, name and
/// type, in order. `None` for a model the writer refuses, by the writer's
/// own check (spec §3.7). A `<description>` element is dropped, not
/// refused (spec §2.4).
type WrittenModel<'a> = (
    &'a crate::tree::ModelKind,
    &'a str,
    bool,
    Vec<(&'a crate::tree::PortDirection, &'a str, Option<&'a str>)>,
);

pub(crate) fn written_form(m: &NodeModel) -> Option<WrittenModel<'_>> {
    let mut refusals = Vec::new();
    crate::reference::check_model(m, &mut refusals);
    if !refusals.is_empty() {
        return None;
    }
    let ports = m
        .ports
        .iter()
        .map(|p| (&p.direction, p.name.as_str(), p.type_name.as_deref()))
        .collect();
    Some((&m.kind, m.id.as_str(), m.editable, ports))
}

/// Whether one of two declarations of a model, in either order, is the
/// reference writer's copy of the other: both write the same, and at most
/// one has a `<description>` (the writer's copy never does, and two
/// descriptions cannot be compared, as the view does not keep their text).
fn written_copy(a: &NodeModel, b: &NodeModel) -> bool {
    !(a.has_description && b.has_description)
        && written_form(a).is_some_and(|w| Some(w) == written_form(b))
}

/// A loaded project (spec §2.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// In load order: the starting document first, then each include
    /// depth-first, in source order.
    documents: Vec<ProjectDocument>,
    /// Document indices in the order the library registers their trees:
    /// a document after everything it includes.
    registration: Vec<usize>,
    /// Each registered tree `ID`, resolved once at load: the document and
    /// the tree's index in its `<root>` element's `children`.
    trees: BTreeMap<String, (usize, usize)>,
    /// What loading found wrong with includes.
    include_diagnostics: Vec<ProjectDiagnostic>,
}

/// One document being loaded, on the chain of includes.
struct Frame {
    document: usize,
    includes: Vec<crate::tree::Include>,
    next: usize,
    base: PathBuf,
}

impl Project {
    /// Load the project starting at `path` from the file system.
    pub fn load(path: &Path) -> Result<Project, LoadError> {
        Project::load_from(path, &mut Disk)
    }

    /// Load the project starting at `path` from `files`.
    ///
    /// Fails only when the starting document cannot be loaded; anything
    /// wrong with an include is a diagnostic, and that include is skipped.
    /// The walk is iterative, so a long chain of includes cannot exhaust
    /// the stack.
    pub fn load_from(path: &Path, files: &mut impl Files) -> Result<Project, LoadError> {
        let read_error = |error| LoadError::Read {
            path: path.to_owned(),
            error,
        };
        let reached = std::path::absolute(path).map_err(read_error)?;
        let (canonical, bytes) = files.open(&reached).map_err(read_error)?;
        let doc = Document::parse(&bytes).map_err(|error| LoadError::Parse {
            path: path.to_owned(),
            error,
        })?;
        let tree = TreeDocument::new(doc).map_err(|error| LoadError::NotATree {
            path: path.to_owned(),
            error,
        })?;

        let mut project = Project {
            documents: Vec::new(),
            registration: Vec::new(),
            trees: BTreeMap::new(),
            include_diagnostics: Vec::new(),
        };
        // Every file loaded so far, and those on the current chain of
        // includes (a subset), by canonical identity.
        let mut loaded: HashSet<PathBuf> = HashSet::new();
        let mut chain: HashSet<PathBuf> = HashSet::new();
        let mut stack: Vec<Frame> = Vec::new();
        project.push(
            &mut stack,
            &mut loaded,
            &mut chain,
            reached,
            canonical,
            tree,
        );

        while let Some(frame) = stack.last_mut() {
            let Some(include) = frame.includes.get(frame.next).cloned() else {
                let document = frame.document;
                project.registration.push(document);
                chain.remove(&project.documents[document].canonical_path);
                stack.pop();
                continue;
            };
            frame.next += 1;
            let from = frame.document;
            let base = frame.base.clone();
            let mut report = |kind, message: String| {
                project.include_diagnostics.push(ProjectDiagnostic {
                    document: from,
                    diagnostic: Diagnostic {
                        kind,
                        offset: include.offset,
                        message,
                    },
                });
            };

            if include.path.is_empty() {
                report(
                    DiagnosticKind::IncompleteInclude,
                    "an <include> without a path, or with an empty one".to_owned(),
                );
                continue;
            }
            let written = PathBuf::from(&include.path);
            if let Some(pkg) = &include.ros_pkg
                && !written.is_absolute()
            {
                report(
                    DiagnosticKind::RosPackageInclude,
                    format!(
                        "include {} is relative to ROS package {pkg}, which cannot be resolved here",
                        include.path
                    ),
                );
                continue;
            }
            let full = if written.is_absolute() {
                written
            } else {
                base.join(written)
            };
            let (canonical, bytes) = match files.open(&full) {
                Ok(opened) => opened,
                Err(e) => {
                    report(
                        DiagnosticKind::UnreadableInclude,
                        format!("cannot read included file {}: {e}", full.display()),
                    );
                    continue;
                }
            };
            if chain.contains(&canonical) {
                report(
                    DiagnosticKind::IncludeCycle,
                    format!(
                        "include {} leads back to a file that includes it; not followed",
                        full.display()
                    ),
                );
                continue;
            }
            if loaded.contains(&canonical) {
                continue;
            }
            let tree = match Document::parse(&bytes) {
                Err(e) => Err(e.to_string()),
                Ok(doc) => TreeDocument::new(doc).map_err(|e| e.to_string()),
            };
            match tree {
                Ok(tree) => {
                    project.push(&mut stack, &mut loaded, &mut chain, full, canonical, tree);
                }
                Err(e) => report(
                    DiagnosticKind::MalformedInclude,
                    format!(
                        "included file {} is not a tree document: {e}",
                        full.display()
                    ),
                ),
            }
        }
        for &document in &project.registration {
            let root = project.documents[document].tree.document().root_element();
            for (index, node) in root.children.iter().enumerate() {
                if let Node::Element(e) = node
                    && e.name == "BehaviorTree"
                    && let Some(id) = e.attribute("ID")
                {
                    project.trees.insert(id.to_owned(), (document, index));
                }
            }
        }
        Ok(project)
    }

    fn push(
        &mut self,
        stack: &mut Vec<Frame>,
        loaded: &mut HashSet<PathBuf>,
        chain: &mut HashSet<PathBuf>,
        path: PathBuf,
        canonical_path: PathBuf,
        tree: TreeDocument,
    ) {
        let document = self.documents.len();
        let base = path.parent().map_or_else(|| path.clone(), Path::to_owned);
        stack.push(Frame {
            document,
            includes: tree.includes(),
            next: 0,
            base,
        });
        loaded.insert(canonical_path.clone());
        chain.insert(canonical_path.clone());
        self.documents.push(ProjectDocument {
            path,
            canonical_path,
            tree,
        });
    }

    /// The loaded documents, in load order: the starting document first.
    pub fn documents(&self) -> &[ProjectDocument] {
        &self.documents
    }

    /// The `<TreeNodesModel>` entries of every document, merged in load
    /// order; for an `ID` declared more than once, the first declaration.
    pub fn models(&self) -> Vec<NodeModel> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<NodeModel> = Vec::new();
        for d in &self.documents {
            for m in d.tree.models() {
                if seen.insert(m.id.clone()) {
                    out.push(m);
                }
            }
        }
        out
    }

    /// The registered trees, by `ID` in byte order of the name (as the
    /// library lists them), each resolved to the registration that wins.
    /// A `<BehaviorTree>` without an `ID` is not listed (the library names
    /// it `BehaviorTree_<n>`; coppice does not).
    pub fn trees(&self) -> Vec<ProjectTree<'_>> {
        self.trees
            .iter()
            .filter_map(|(id, &at)| self.resolve(id, at))
            .collect()
    }

    /// The tree `id` resolves to.
    pub fn tree(&self, id: &str) -> Option<ProjectTree<'_>> {
        let (id, &at) = self.trees.get_key_value(id)?;
        self.resolve(id, at)
    }

    /// The starting document's `main_tree_to_execute`, if any.
    pub fn main_tree(&self) -> Option<&str> {
        self.documents.first().and_then(|d| {
            d.tree
                .document()
                .root_element()
                .attribute("main_tree_to_execute")
        })
    }

    fn resolve<'a>(
        &'a self,
        id: &'a str,
        (document, index): (usize, usize),
    ) -> Option<ProjectTree<'a>> {
        let root = self.documents.get(document)?.tree.document().root_element();
        match root.children.get(index)? {
            Node::Element(element) => Some(ProjectTree {
                id,
                document,
                element,
            }),
            _ => None,
        }
    }

    /// Write document `document` as the reference writes a tree file
    /// saved through this project (spec §3.2), with the project's merged
    /// models.
    ///
    /// Refuses, besides what [`crate::write_tree`] refuses (spec §3.7):
    /// - any diagnostic of this project in that document, project-level
    ///   ones included (a subtree that names no tree);
    /// - any model diagnostic in any document, since the merged models
    ///   fill the model block;
    /// - any save while an include is unresolved, as the unreadable file
    ///   may declare a model the save depends on.
    ///
    /// A model declared again in another document than the first to
    /// declare it (a `DuplicateModel` there) is ignored, so it refuses
    /// nothing, and a save can refresh a tree file's stale copy of a
    /// project model; this file's own declaration that is not the writer's
    /// copy of the winner, which the save replaces or drops, is named in
    /// [`Written::notes`]. Two exceptions refuse: either declaration is a
    /// `SubTree` model, which the library itself reads; or this file holds
    /// the declaration that wins, its tree does not use the model, and the
    /// next declaration in load order, which would win once the save drops
    /// it, is not the writer's copy of it. A repeat within this document is
    /// refused by the writer, as before (spec §3.7).
    ///
    /// A refusal about a declared model points into the document that
    /// declared it.
    ///
    /// # Panics
    ///
    /// If `document` is not an index into [`Project::documents`].
    pub fn write_reference(
        &self,
        document: usize,
        options: &ReferenceOptions,
    ) -> Result<Written, Vec<ProjectDiagnostic>> {
        let d = &self.documents[document];
        let all = self.diagnostics();
        let blocking: Vec<ProjectDiagnostic> = all
            .iter()
            .filter(|p| {
                // A later declaration of a model ID is ignored wherever it
                // is, so it never changes what this save writes: the block
                // is filled from the declaration that wins (spec §3.7).
                p.diagnostic.kind != DiagnosticKind::DuplicateModel
                    && (p.document == document
                        || matches!(
                            p.diagnostic.kind,
                            DiagnosticKind::UnknownModelKind
                                | DiagnosticKind::IncompleteModel
                                | DiagnosticKind::DuplicateModelsBlock
                                | DiagnosticKind::ModelShadowsBuiltin
                        ))
            })
            .cloned()
            .collect();
        let redeclared = self.redeclared();
        let mut blocking = blocking;
        for r in &redeclared {
            if r.winner.kind == crate::tree::ModelKind::SubTree
                || r.loser.kind == crate::tree::ModelKind::SubTree
            {
                blocking.push(r.diagnostic(self));
            }
        }
        blocking.sort_by_key(|p| (p.document, p.diagnostic.offset));
        if !blocking.is_empty() {
            return Err(blocking);
        }
        // Which document each merged model came from: the first to declare
        // its ID, as `models` merges.
        let mut origin: HashMap<String, usize> = HashMap::new();
        for (i, doc) in self.documents.iter().enumerate() {
            for m in doc.tree.models() {
                origin.entry(m.id).or_insert(i);
            }
        }
        let mut written = write_parts(&d.tree, &self.models(), options).map_err(|r| {
            let mut out: Vec<ProjectDiagnostic> = r
                .tree
                .into_iter()
                .map(|diagnostic| ProjectDiagnostic {
                    document,
                    diagnostic,
                })
                .collect();
            out.extend(
                r.models
                    .into_iter()
                    .map(|(id, diagnostic)| ProjectDiagnostic {
                        document: origin.get(&id).copied().unwrap_or(document),
                        diagnostic,
                    }),
            );
            out.sort_by_key(|p| (p.document, p.diagnostic.offset));
            out
        })?;
        // A winning declaration this save drops, whose ID the next
        // declaration in load order would then take over, differently.
        let mut handed_over: Vec<ProjectDiagnostic> = Vec::new();
        // A repeat of an ID within this document never gets here: the
        // writer has refused it.
        for m in d.tree.models() {
            if origin.get(&m.id) != Some(&document) || written.models.contains(&m.id) {
                continue;
            }
            if let Some((next, n)) = self.next_declaration(&m.id, document)
                && !written_copy(&m, &n)
            {
                handed_over.push(ProjectDiagnostic {
                    document,
                    diagnostic: Diagnostic {
                        kind: DiagnosticKind::DuplicateModel,
                        offset: m.offset,
                        message: format!(
                            "this save drops model {}, which the tree does not use; the declaration in {}, which is not the writer's copy of this one, would then be used",
                            m.id,
                            self.documents[next].path.display()
                        ),
                    },
                });
            }
        }
        if !handed_over.is_empty() {
            return Err(handed_over);
        }
        // This file's own differing declarations, which the save replaces
        // or drops.
        for r in redeclared.iter().filter(|r| r.loser_document == document) {
            let what = if written.models.contains(&r.loser.id) {
                "the save writes that one instead"
            } else {
                "the save drops it, as the tree does not use the model"
            };
            written.notes.push(Diagnostic {
                kind: DiagnosticKind::DuplicateModel,
                offset: r.loser.offset,
                message: format!(
                    "this file's declaration of model {} is not the writer's copy of the one in {}; {what}",
                    r.loser.id,
                    self.documents[r.winner_document].path.display()
                ),
            });
        }
        let unresolved: Vec<ProjectDiagnostic> = all
            .into_iter()
            .filter(|p| {
                matches!(
                    p.diagnostic.kind,
                    DiagnosticKind::UnreadableInclude
                        | DiagnosticKind::MalformedInclude
                        | DiagnosticKind::RosPackageInclude
                        | DiagnosticKind::IncompleteInclude
                )
            })
            .collect();
        // An unreadable file may declare a model this save depends on: one
        // the block holds (a duplicate the project would then refuse, or
        // the declaration that would win), the one the V3 importer would
        // otherwise create, or one naming a built-in or subtree node,
        // which the writer refuses when it can see it. Even an empty block
        // depends on it, so any unresolved include blocks the save.
        if !unresolved.is_empty() {
            let mut out = unresolved;
            out.push(ProjectDiagnostic {
                document,
                diagnostic: Diagnostic {
                    kind: DiagnosticKind::NotInRecord,
                    offset: d.tree.document().root_element().span.start,
                    message: format!(
                        "an include is unresolved, and a model this save depends on may be declared there (the block holds [{}])",
                        written.models.join(", ")
                    ),
                },
            });
            out.sort_by_key(|p| (p.document, p.diagnostic.offset));
            return Err(out);
        }
        Ok(written)
    }

    /// Each model declared again, differently, in a later document than
    /// the first to declare its `ID`: the later declaration (the first in
    /// its document) against the one that wins. A declaration that is the
    /// winner's written copy is not listed (spec §2.3.1).
    fn redeclared(&self) -> Vec<Redeclared> {
        let mut winners: HashMap<String, (usize, NodeModel)> = HashMap::new();
        let mut out = Vec::new();
        for (document, d) in self.documents.iter().enumerate() {
            let mut here: HashSet<String> = HashSet::new();
            for m in d.tree.models() {
                if !here.insert(m.id.clone()) {
                    continue;
                }
                match winners.get(&m.id) {
                    None => {
                        winners.insert(m.id.clone(), (document, m));
                    }
                    Some((w, winner)) if *w != document && !written_copy(winner, &m) => {
                        out.push(Redeclared {
                            winner_document: *w,
                            winner: winner.clone(),
                            loser_document: document,
                            loser: m,
                        });
                    }
                    Some(_) => {}
                }
            }
        }
        out
    }

    /// The first declaration of `id` in a document loaded after
    /// `document`, with that document's index.
    fn next_declaration(&self, id: &str, document: usize) -> Option<(usize, NodeModel)> {
        self.documents
            .iter()
            .enumerate()
            .skip(document + 1)
            .find_map(|(i, d)| {
                d.tree
                    .models()
                    .into_iter()
                    .find(|m| m.id == id)
                    .map(|m| (i, m))
            })
    }

    /// Everything worth reporting across the project, sorted by document
    /// and then offset: each document's own diagnostics with its nodes
    /// checked against the merged [`Project::models`], what loading found
    /// wrong with includes, and the checks that need every document.
    pub fn diagnostics(&self) -> Vec<ProjectDiagnostic> {
        let models = self.models();
        let lookup = model_lookup(&models);
        let mut out = self.include_diagnostics.clone();
        let mut push = |document, kind, offset, message| {
            out.push(ProjectDiagnostic {
                document,
                diagnostic: Diagnostic {
                    kind,
                    offset,
                    message,
                },
            });
        };

        for (document, d) in self.documents.iter().enumerate() {
            for diagnostic in d.tree.diagnostics_with_lookup(&lookup) {
                push(
                    document,
                    diagnostic.kind,
                    diagnostic.offset,
                    diagnostic.message,
                );
            }
        }

        // A model declared again in a later document, reported at its first
        // declaration in that document, unless each declaration so far is
        // the reference writer's copy of it or the other way round: a tree
        // file saved in reference mode repeats the project's models in its
        // own block (spec §2.3.1). Repeats within one document are already
        // reported by that document.
        let mut first_in: HashMap<String, (usize, Vec<NodeModel>)> = HashMap::new();
        for (document, d) in self.documents.iter().enumerate() {
            let mut here: HashSet<String> = HashSet::new();
            for m in d.tree.models() {
                if !here.insert(m.id.clone()) {
                    continue;
                }
                match first_in.get_mut(&m.id) {
                    Some((_, earlier)) if earlier.iter().all(|e| written_copy(e, &m)) => {
                        earlier.push(m);
                    }
                    Some(&mut (first, _)) => push(
                        document,
                        DiagnosticKind::DuplicateModel,
                        m.offset,
                        format!(
                            "model {} is already declared in {}; that one is used",
                            m.id,
                            self.documents[first].path.display()
                        ),
                    ),
                    None => {
                        first_in.insert(m.id.clone(), (document, vec![m]));
                    }
                }
            }
        }

        // Trees replaced by a later registration of the same ID.
        let mut registered: BTreeMap<&str, usize> = BTreeMap::new();
        for &document in &self.registration {
            for element in self.documents[document].tree.behavior_trees() {
                let Some(id) = element.attribute("ID") else {
                    continue;
                };
                if let Some(earlier) = registered.insert(id, document) {
                    push(
                        document,
                        DiagnosticKind::DuplicateTree,
                        element.span.start,
                        format!(
                            "tree {id} replaces the tree of the same ID in {}",
                            self.documents[earlier].path.display()
                        ),
                    );
                }
            }
        }

        if let Some(root) = self
            .documents
            .first()
            .map(|d| d.tree.document().root_element())
            && let Some(a) = root
                .attributes
                .iter()
                .find(|a| a.name == "main_tree_to_execute")
            && !registered.contains_key(a.value.as_str())
        {
            push(
                0,
                DiagnosticKind::UnknownMainTree,
                a.name_span.start,
                format!("main_tree_to_execute names {}, which no tree has", a.value),
            );
        }

        for (document, d) in self.documents.iter().enumerate() {
            for tree in d.tree.behavior_trees() {
                let mut stack: Vec<&Element> = tree.child_elements().collect();
                while let Some(e) = stack.pop() {
                    stack.extend(e.child_elements());
                    if (e.name == "SubTree" || e.name == "SubTreePlus")
                        && let Some(id) = e.attribute("ID")
                        && !registered.contains_key(id)
                    {
                        push(
                            document,
                            DiagnosticKind::UnknownSubTree,
                            e.span.start,
                            format!(
                                "<{}> names tree {id}, which the project has no tree of",
                                e.name
                            ),
                        );
                    }
                }
            }
        }

        out.sort_by_key(|p| (p.document, p.diagnostic.offset));
        out
    }
}

/// A model declared again, differently, in a later document.
struct Redeclared {
    winner_document: usize,
    winner: NodeModel,
    loser_document: usize,
    loser: NodeModel,
}

impl Redeclared {
    /// The `DuplicateModel` at the later declaration.
    fn diagnostic(&self, project: &Project) -> ProjectDiagnostic {
        ProjectDiagnostic {
            document: self.loser_document,
            diagnostic: Diagnostic {
                kind: DiagnosticKind::DuplicateModel,
                offset: self.loser.offset,
                message: format!(
                    "model {} is already declared, differently, in {}; the library reads SubTree models itself, so a save waits until the two agree",
                    self.loser.id,
                    project.documents[self.winner_document].path.display()
                ),
            },
        }
    }
}
