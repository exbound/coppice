//! The reference project export (F8; spec §3.3) against the reference
//! application's own exported project files, the F8 rows of the spec's §8
//! oracle table, plus the export's refusals.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use coppice_doc::{DiagnosticKind, Files, Project, ReferenceOptions, WriteMode};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/reference")
}

fn read(path: &Path) -> String {
    String::from_utf8(fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

/// Compare, showing both texts on failure.
fn assert_bytes(got: &str, want: &str, what: &str) {
    assert!(
        got == want,
        "{what}: output differs\n--- got ---\n{got}\n--- want ---\n{want}"
    );
}

/// The destination as `export_reference` takes it: canonical.
fn real(directory: &Path) -> PathBuf {
    fs::canonicalize(directory).unwrap_or_else(|e| panic!("{}: {e}", directory.display()))
}

fn export(project: &Path, directory: &Path, options: &ReferenceOptions) -> String {
    let p = Project::load(project).unwrap();
    p.export_reference(&real(directory), options)
        .unwrap_or_else(|e| panic!("{}: refused: {e:#?}", project.display()))
        .text
}

fn without_includes(text: &str) -> (String, usize) {
    let kept: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("<include "))
        .collect();
    let count = text.lines().count() - kept.len();
    (kept.join("\n") + "\n", count)
}

/// Copy `from` (a directory, or a file) to `to`.
fn copy(from: &Path, to: &Path) {
    if from.is_dir() {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            copy(&entry.path(), &to.join(entry.file_name()));
        }
    } else {
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(from, to).unwrap();
    }
}

/// The O-18b capture layout, rebuilt under the build's scratch directory,
/// as far as the written include lines record it: the third set under
/// `o-fixtures-3/` and the first set's `in-o4-paths/abs.xml` under
/// `o-fixtures/`, where `in-original`'s absolute include pointed (the
/// published copy carries a neutral path, which this rewrites to the
/// file's place here), each beside the fourth set's directory. That
/// directory's name is not recorded; `set-4` stands for it.
fn capture_layout(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    copy(&fixtures().join("o-answers-3"), &root.join("o-fixtures-3"));
    copy(&fixtures().join("o-answers-4"), &root.join("set-4"));
    let abs = root.join("o-fixtures/in-o4-paths/abs.xml");
    copy(&fixtures().join("o-answers/in-o4-paths/abs.xml"), &abs);
    let proj = root.join("set-4/in-original/proj.btproj");
    let text = read(&proj);
    let neutral = "/abs/in-o4-paths/abs.xml";
    assert_eq!(text.matches(neutral).count(), 1);
    fs::write(&proj, text.replace(neutral, abs.to_str().unwrap())).unwrap();
    root
}

#[test]
fn f8_o18_an_export_writes_the_project_file_with_includes_pointing_back() {
    // All four exports of the same project wrote the same bytes, the
    // modified-tree one included (its tree was saved in place).
    let input = fixtures().join("o-answers-3/in-o18-proj/proj.btproj");
    for out in [
        "out-o18-copy",
        "out-o18-only",
        "out-o18-open",
        "out-o18-mod",
    ] {
        let dir = fixtures().join("o-answers-3").join(out);
        let got = export(&input, &dir, &ReferenceOptions::default());
        assert_bytes(&got, &read(&dir.join("proj.btproj")), out);
    }
}

#[test]
fn f8_o18b_every_include_form_is_rewritten_relative_to_the_destination() {
    let root = capture_layout("o18b");
    let four = root.join("set-4");
    for (input, out) in [
        (
            root.join("o-fixtures-3/in-o18-proj/proj.btproj"),
            "out-o18b-control",
        ),
        (four.join("in-no-abs/proj.btproj"), "out-o18b-no-abs"),
        (
            four.join("in-no-abs-no-parent/proj.btproj"),
            "out-o18b-no-abs-no-parent",
        ),
    ] {
        let dir = four.join(out);
        let got = export(&input, &dir, &ReferenceOptions::default());
        assert_bytes(&got, &read(&dir.join("proj.btproj")), out);
    }
}

/// The original O-4 project is where the record leaves the include order
/// open (spec §3.3 rule 4): the reference wrote the absolute include's
/// `../../` path last, which sorting on the written path does not give.
/// The export refuses; each include line it would write is the
/// reference's.
#[test]
fn f8_o18b_the_original_include_order_is_not_settled() {
    let root = capture_layout("o18b-original");
    let input = root.join("set-4/in-original/proj.btproj");
    let dir = real(&root.join("set-4/out-o18b-original"));
    let p = Project::load(&input).unwrap();
    let r = p
        .export_reference(&dir, &ReferenceOptions::default())
        .unwrap_err();
    let kinds: Vec<_> = r.iter().map(|d| (d.document, d.diagnostic.kind)).collect();
    assert_eq!(kinds, [(0, DiagnosticKind::NotInRecord)]);
    assert!(r[0].diagnostic.message.contains("include order"), "{r:?}");
    let want = read(&dir.join("proj.btproj"));
    let mut want: Vec<&str> = want.lines().filter(|l| l.contains("<include ")).collect();
    want.sort();
    let mut got: Vec<String> = p
        .documents()
        .iter()
        .skip(1)
        .map(|d| {
            let rel = pathdiff(&dir, &d.canonical_path);
            format!("    <include path=\"{rel}\"/>")
        })
        .collect();
    got.sort();
    assert_eq!(got, want);
}

/// The relative path from directory `from` to file `to`, both canonical.
fn pathdiff(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_owned(); f.len() - common];
    parts.extend(
        t[common..]
            .iter()
            .map(|c| c.as_os_str().to_str().unwrap().to_owned()),
    );
    parts.join("/")
}

#[test]
fn f8_an_exported_project_exports_to_the_same_bytes() {
    // The reference's own output, carrying its models comment, as input.
    let dir = fixtures().join("o-answers-3/out-o18-only");
    let got = export(&dir.join("proj.btproj"), &dir, &ReferenceOptions::default());
    assert_bytes(&got, &read(&dir.join("proj.btproj")), "re-export");
}

/// Rows whose include lines point where the recorded session had last
/// saved each tree (the second set) or at copies beside the export (the
/// first set): everything but the include lines is compared, and their
/// number.
#[test]
fn f8_the_earlier_sets_outside_their_include_lines() {
    let target = |t: &str| ReferenceOptions {
        target: t.to_owned(),
        ..ReferenceOptions::default()
    };
    let v3 = ReferenceOptions {
        mode: WriteMode::V3,
        ..ReferenceOptions::default()
    };
    let f = fixtures();
    let rows: Vec<(PathBuf, PathBuf, ReferenceOptions)> = vec![
        (
            f.join("o-answers/in-o2-same-corrected/proj.btproj"),
            f.join("o-answers/out-o2-same/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers/in-o2-diff-corrected/proj.btproj"),
            f.join("o-answers/out-o2-diff/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers/in-o6-model/proj.btproj"),
            f.join("o-answers/out-o6/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers-2/in-o14-models/proj.btproj"),
            f.join("o-answers-2/out-o14-export/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers-2/in-o16-stamps/proj-stamp.btproj"),
            f.join("o-answers-2/out-o16b-export/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers-2/in-o16-stamps/proj-411.btproj"),
            f.join("o-answers-2/out-o16a/proj.btproj"),
            target("4.11"),
        ),
        (
            f.join("o-answers-2/out-o11-corrected/proj.btproj"),
            f.join("o-answers-2/out-o11/proj.btproj"),
            ReferenceOptions::default(),
        ),
        (
            f.join("o-answers-2/in-o12-v3/proj.btproj"),
            f.join("o-answers-2/out-o12-export/proj.btproj"),
            v3,
        ),
    ];
    for (input, output, options) in rows {
        let got = export(&input, output.parent().unwrap(), &options);
        let (got, n) = without_includes(&got);
        let (want, m) = without_includes(&read(&output));
        assert_bytes(&got, &want, &output.display().to_string());
        assert_eq!(n, m, "{}: include lines", output.display());
    }
}

#[test]
fn f8_notes_say_what_the_reference_would_have_prompted() {
    let f = fixtures();
    let p = Project::load(&f.join("o-answers/in-o2-diff-corrected/proj.btproj")).unwrap();
    let e = p
        .export_reference(
            &real(&f.join("o-answers/out-o2-diff")),
            &ReferenceOptions::default(),
        )
        .unwrap();
    let kinds: Vec<_> = e
        .notes
        .iter()
        .map(|n| (n.document, n.diagnostic.kind))
        .collect();
    assert_eq!(kinds, [(0, DiagnosticKind::StampRaised)]);

    let p = Project::load(&f.join("o-answers-2/in-o12-v3/proj.btproj")).unwrap();
    let v3 = ReferenceOptions {
        mode: WriteMode::V3,
        ..ReferenceOptions::default()
    };
    let e = p
        .export_reference(&real(&f.join("o-answers-2/out-o12-export")), &v3)
        .unwrap();
    let kinds: Vec<_> = e
        .notes
        .iter()
        .map(|n| (n.document, n.diagnostic.kind))
        .collect();
    assert_eq!(kinds, [(1, DiagnosticKind::ModelCreated)]);
    assert_eq!(e.models, ["MoveBase", "Script"]);
}

/// An in-memory file set; identity is the lexically normalized path,
/// after following the links (alias -> target) in `LINKS`.
struct Mem(HashMap<PathBuf, Vec<u8>>);

const LINKS: &[(&str, &str)] = &[("/p/link.xml", "/p/t.xml")];

impl Files for Mem {
    fn open(&mut self, path: &Path) -> io::Result<(PathBuf, Vec<u8>)> {
        let mut n = PathBuf::new();
        for c in path.components() {
            match c {
                Component::ParentDir => {
                    n.pop();
                }
                Component::CurDir => {}
                other => n.push(other),
            }
        }
        let n = LINKS
            .iter()
            .find(|(alias, _)| Path::new(alias) == n)
            .map_or(n, |(_, target)| PathBuf::from(target));
        match self.0.get(&n) {
            Some(b) => Ok((n, b.clone())),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "no such file")),
        }
    }
}

const TREE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<root BTCPP_format="4">
  <BehaviorTree ID="T">
    <AlwaysSuccess/>
  </BehaviorTree>
</root>
"#;

fn mem_export(
    project: &str,
    others: &[(&str, &str)],
    options: &ReferenceOptions,
) -> Result<String, Vec<(usize, DiagnosticKind, String)>> {
    let mut files: HashMap<PathBuf, Vec<u8>> = others
        .iter()
        .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    files.insert(PathBuf::from("/p/proj.btproj"), project.as_bytes().to_vec());
    let p = Project::load_from(Path::new("/p/proj.btproj"), &mut Mem(files)).unwrap();
    p.export_reference(Path::new("/out"), options)
        .map(|e| e.text)
        .map_err(|e| {
            e.into_iter()
                .map(|d| (d.document, d.diagnostic.kind, d.diagnostic.message))
                .collect()
        })
}

fn project(body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root BTCPP_format=\"4\" project_name=\"P\">\n{body}</root>\n"
    )
}

fn refused(project: &str, others: &[(&str, &str)]) -> Vec<(usize, DiagnosticKind, String)> {
    mem_export(project, others, &ReferenceOptions::default())
        .expect_err("the export should be refused")
}

#[test]
fn a_plain_project_exports() {
    let got = mem_export(
        &project("  <include path=\"t.xml\"/>\n"),
        &[("/p/t.xml", TREE)],
        &ReferenceOptions::default(),
    )
    .unwrap();
    assert_eq!(
        got,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <root BTCPP_format=\"4\" BTCPP_version=\"4.10\" project_name=\"P\">\n    \
         <include path=\"../p/t.xml\"/>\n    \
         <!-- Description of Node Models (used by Groot) -->\n    \
         <TreeNodesModel/>\n</root>\n"
    );
}

/// Export a project at `/x/a/proj.btproj` with `includes` (written
/// path, file path) to `/x/out`.
fn order(includes: &[(&str, &str)]) -> Result<Vec<String>, Vec<DiagnosticKind>> {
    order_at("/x/a", "/x/out", includes)
}

/// Export a project at `<project>/proj.btproj` to `destination`.
fn order_at(
    project: &str,
    destination: &str,
    includes: &[(&str, &str)],
) -> Result<Vec<String>, Vec<DiagnosticKind>> {
    let lines: String = includes
        .iter()
        .map(|(w, _)| format!("  <include path=\"{w}\"/>\n"))
        .collect();
    let proj = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root BTCPP_format=\"4\" project_name=\"P\">\n{lines}</root>\n"
    );
    let mut files: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    let start = format!("{project}/proj.btproj");
    files.insert(PathBuf::from(&start), proj.into_bytes());
    for (i, (_, file)) in includes.iter().enumerate() {
        let tree = TREE.replace("\"T\"", &format!("\"T{i}\""));
        files.insert(PathBuf::from(file), tree.into_bytes());
    }
    let p = Project::load_from(Path::new(&start), &mut Mem(files)).unwrap();
    p.export_reference(Path::new(destination), &ReferenceOptions::default())
        .map(|e| {
            e.text
                .lines()
                .filter(|l| l.contains("<include"))
                .map(str::to_owned)
                .collect()
        })
        .map_err(|r| r.into_iter().map(|d| d.diagnostic.kind).collect())
}

#[test]
fn includes_are_sorted_where_the_candidate_orders_agree() {
    // The source order is the reverse, as in O-16b.
    assert_eq!(
        order(&[("z.xml", "/x/a/z.xml"), ("sub/b.xml", "/x/a/sub/b.xml")]).unwrap(),
        [
            "    <include path=\"../a/sub/b.xml\"/>",
            "    <include path=\"../a/z.xml\"/>"
        ]
    );
}

#[test]
fn an_include_order_the_record_does_not_settle_is_refused() {
    // From /x/out, /y/b.xml is written ../../y/b.xml, which sorts before
    // ../a/z.xml; resolved, /x/a/z.xml sorts first.
    assert_eq!(
        order(&[("../../y/b.xml", "/y/b.xml"), ("z.xml", "/x/a/z.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // Written and resolved orders agree, but an include absolute in the
    // source does not come last.
    assert_eq!(
        order(&[("/x/a/b.xml", "/x/a/b.xml"), ("z.xml", "/x/a/z.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // Neither absolute: written and resolved orders put ../../a.xml
    // first, but the record's one `../../` include was written last.
    assert_eq!(
        order(&[("z.xml", "/x/a/z.xml"), ("../../a.xml", "/a.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // One depth, no absolute include: the written (and resolved) order
    // puts ../a.xml first, but on the source path the include leaving the
    // project's directory comes last.
    assert_eq!(
        order(&[("z.xml", "/x/a/z.xml"), ("../a.xml", "/x/a.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // Each rule alone disagreeing (spec §3.3 rule 4). The written path
    // alone: `../../y/b.xml` sorts before `../a/sub/t.xml`, while the
    // resolved path, depth and source put the absolute include last.
    assert_eq!(
        order(&[("sub/t.xml", "/x/a/sub/t.xml"), ("/y/b.xml", "/y/b.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // Depth alone: exported into a directory inside the project,
    // `b.xml` (no `..`) follows `../a.xml` on every other rule.
    assert_eq!(
        order_at(
            "/x/a",
            "/x/a/out",
            &[("a.xml", "/x/a/a.xml"), ("out/b.xml", "/x/a/out/b.xml")]
        ),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // The resolved path alone: `../-a/z.xml` sorts before `../../q.xml`
    // ('-' < '.'), as depth and source agree, but `/q.xml` sorts before
    // `/x/-a/z.xml`.
    assert_eq!(
        order_at(
            "/x/-a",
            "/x/out",
            &[("z.xml", "/x/-a/z.xml"), ("../../q.xml", "/q.xml")]
        ),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // Case and digit runs: byte order differs from case-folded and from
    // natural order.
    assert_eq!(
        order(&[("a.xml", "/x/a/a.xml"), ("B.xml", "/x/a/B.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    assert_eq!(
        order(&[("t2.xml", "/x/a/t2.xml"), ("t10.xml", "/x/a/t10.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    assert_eq!(
        order(&[("t2.xml", "/x/a/t2.xml"), ("t3.xml", "/x/a/t3.xml")]).unwrap(),
        [
            "    <include path=\"../a/t2.xml\"/>",
            "    <include path=\"../a/t3.xml\"/>"
        ]
    );
    // Ties under case folding and under numeric comparison.
    assert_eq!(
        order(&[("a.xml", "/x/a/a.xml"), ("A.xml", "/x/a/A.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    assert_eq!(
        order(&[("t1.xml", "/x/a/t1.xml"), ("t01.xml", "/x/a/t01.xml")]),
        Err(vec![DiagnosticKind::NotInRecord])
    );
    // A source path spelled with `.` or a `..` after a name.
    for spelled in [
        "./../a.xml",
        "sub/../../a.xml",
        "./b.xml",
        "sub/./b.xml",
        "sub//b.xml",
    ] {
        let file = match spelled {
            "./b.xml" => "/x/a/b.xml",
            "sub/./b.xml" | "sub//b.xml" => "/x/a/sub/b.xml",
            _ => "/x/a.xml",
        };
        assert_eq!(
            order(&[("z.xml", "/x/a/z.xml"), (spelled, file)]),
            Err(vec![DiagnosticKind::NotInRecord]),
            "{spelled}"
        );
    }
    // ... and where it does come last, all the rules agree.
    assert_eq!(
        order(&[("/x/a/z.xml", "/x/a/z.xml"), ("b.xml", "/x/a/b.xml")]).unwrap(),
        [
            "    <include path=\"../a/b.xml\"/>",
            "    <include path=\"../a/z.xml\"/>"
        ]
    );
}

#[test]
fn the_project_files_models_are_written_unwrapped_and_sorted() {
    let got = mem_export(
        &project(
            "  <include path=\"t.xml\"/>\n  <TreeNodesModel>\n    <Condition ID=\"Z\"/>\n    <Action ID=\"A\" editable=\"true\">\n      <description>d</description>\n      <input_port name=\"p\" type=\"int\"/>\n    </Action>\n  </TreeNodesModel>\n",
        ),
        &[("/p/t.xml", TREE)],
        &ReferenceOptions::default(),
    )
    .unwrap();
    assert!(
        got.ends_with(
            "    <TreeNodesModel>\n        <Action ID=\"A\" editable=\"true\">\n            <input_port name=\"p\" type=\"int\"/>\n        </Action>\n        <Condition ID=\"Z\"/>\n    </TreeNodesModel>\n</root>\n"
        ),
        "{got}"
    );
}

#[test]
fn a_tree_files_copy_of_a_project_model_is_not_refused() {
    let models = "  <TreeNodesModel>\n    <Action ID=\"M\"/>\n  </TreeNodesModel>\n";
    let tree = TREE.replace("</root>", &format!("{models}</root>"));
    mem_export(
        &project(&format!("  <include path=\"t.xml\"/>\n{models}")),
        &[("/p/t.xml", &tree)],
        &ReferenceOptions::default(),
    )
    .unwrap();
}

fn kinds(r: &[(usize, DiagnosticKind, String)]) -> Vec<(usize, DiagnosticKind)> {
    r.iter().map(|(d, k, _)| (*d, *k)).collect()
}

#[test]
fn what_the_record_does_not_cover_is_refused() {
    let inc = "  <include path=\"t.xml\"/>\n";
    let t = [("/p/t.xml", TREE)];
    let not = DiagnosticKind::NotInRecord;

    // A model only a tree file declares.
    let tree = TREE.replace(
        "</root>",
        "  <TreeNodesModel>\n    <Action ID=\"M\"/>\n  </TreeNodesModel>\n</root>",
    );
    assert_eq!(
        kinds(&refused(&project(inc), &[("/p/t.xml", &tree)])),
        [(1, not)]
    );
    // Root attributes: another one, and no project_name.
    let p = project(inc).replace(
        "project_name=\"P\"",
        "project_name=\"P\" main_tree_to_execute=\"T\"",
    );
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(inc).replace(" project_name=\"P\"", "");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A tree in the project file.
    let p = project(&format!(
        "{inc}  <BehaviorTree ID=\"U\">\n    <AlwaysSuccess/>\n  </BehaviorTree>\n"
    ));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A ros_pkg include, absolute so the loader reads it.
    let p = project("  <include ros_pkg=\"x\" path=\"/p/t.xml\"/>\n");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A comment of the user's; the reference's own is accepted.
    let p = project(&format!("  <!-- mine -->\n{inc}"));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!(
        "{inc}  <!-- Description of Node Models (used by Groot) -->\n"
    ));
    mem_export(&p, &t, &ReferenceOptions::default()).unwrap();
    // One file included twice.
    let p = project(&format!("{inc}{inc}"));
    let r = refused(&p, &t);
    assert_eq!(kinds(&r), [(0, not)]);
    assert!(r[0].2.contains("second include"), "{r:?}");
    // One file included twice, through a symbolic link.
    let p = project(&format!("{inc}  <include path=\"link.xml\"/>\n"));
    let r = refused(&p, &t);
    assert_eq!(kinds(&r), [(0, not)]);
    assert!(r[0].2.contains("second include"), "{r:?}");
    // A tab in a value.
    let p = project(inc).replace("project_name=\"P\"", "project_name=\"a&#9;b\"");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A byte-order mark, and a processing instruction before the root and
    // inside it.
    let p = format!("\u{feff}{}", project(inc));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(inc).replace("<root", "<?pi x?>\n<root");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!("{inc}  <?pi x?>\n"));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // DOCTYPE, CDATA, and text outside an element, at the root and
    // directly inside the model block.
    let p = project(inc).replace("<root", "<!DOCTYPE root>\n<root");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!("{inc}  <![CDATA[x]]>\n"));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!("{inc}  stray\n"));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!(
        "{inc}  <TreeNodesModel>junk <Action ID=\"U\"/></TreeNodesModel>\n"
    ));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // An attribute on the model block; an include with a child.
    let p = project(&format!("{inc}  <TreeNodesModel x=\"1\"/>\n"));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project("  <include path=\"t.xml\"><x/></include>\n");
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A declared model the writer cannot write, used or not, and a
    // SubTree model.
    let p = project(&format!(
        "{inc}  <TreeNodesModel>\n    <Action ID=\"U\">\n      <input_port name=\"p\" default=\"1\"/>\n    </Action>\n  </TreeNodesModel>\n"
    ));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    let p = project(&format!(
        "{inc}  <TreeNodesModel>\n    <SubTree ID=\"S\"/>\n  </TreeNodesModel>\n"
    ));
    assert_eq!(kinds(&refused(&p, &t)), [(0, not)]);
    // A format that is not the mode's, and a stamp in V3 mode.
    let v3 = ReferenceOptions {
        mode: WriteMode::V3,
        ..ReferenceOptions::default()
    };
    let r = mem_export(&project(inc), &t, &v3).unwrap_err();
    assert!(
        r.iter()
            .any(|(d, k, m)| *d == 0 && *k == not && m.contains("BTCPP_format")),
        "{r:?}"
    );
    let tree3 = TREE.replace("BTCPP_format=\"4\"", "BTCPP_format=\"3\"");
    let p = project(inc).replace(
        "BTCPP_format=\"4\"",
        "BTCPP_format=\"3\" BTCPP_version=\"4.10\"",
    );
    let r = mem_export(&p, &[("/p/t.xml", &tree3)], &v3).unwrap_err();
    assert!(
        r.iter()
            .any(|(d, k, m)| *d == 0 && *k == not && m.contains("V3 mode")),
        "{r:?}"
    );
    // A stamp newer than the target.
    let p = project(inc).replace("project_name", "BTCPP_version=\"4.11\" project_name");
    assert_eq!(kinds(&refused(&p, &t)), [(0, DiagnosticKind::NewerStamp)]);
}

#[test]
fn a_project_with_a_problem_anywhere_is_refused() {
    let inc = "  <include path=\"t.xml\"/>\n";
    // An unresolved include.
    let r = refused(&project(inc), &[]);
    assert_eq!(kinds(&r), [(0, DiagnosticKind::UnreadableInclude)]);
    // A tree file the reference writer refuses to save.
    let tree = TREE.replace("<AlwaysSuccess/>", "<AlwaysSuccess _skipIf=\"x\"/>");
    let r = refused(&project(inc), &[("/p/t.xml", &tree)]);
    assert!(!r.is_empty() && r.iter().all(|(d, _, _)| *d == 1), "{r:?}");
}

#[test]
fn v3_the_importer_must_agree_across_tree_files() {
    let v3 = ReferenceOptions {
        mode: WriteMode::V3,
        ..ReferenceOptions::default()
    };
    let tree = |id: &str, node: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root BTCPP_format=\"3\">\n  <BehaviorTree ID=\"{id}\">\n    <Sequence>\n      {node}\n    </Sequence>\n  </BehaviorTree>\n</root>\n"
        )
    };
    let p = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<root BTCPP_format=\"3\" project_name=\"P\">\n  <include path=\"a.xml\"/>\n  <include path=\"b.xml\"/>\n</root>\n";
    let a = tree("A", "<Go x=\"1\"/>");
    let same = tree("B", "<Go x=\"2\"/>");
    let other = tree("B", "<Go y=\"2\"/>");
    let got = mem_export(p, &[("/p/a.xml", &a), ("/p/b.xml", &same)], &v3).unwrap();
    assert!(
        got.contains(
            "        <Action ID=\"Go\" editable=\"true\">\n            <input_port name=\"x\"/>\n"
        ),
        "{got}"
    );
    let r = mem_export(p, &[("/p/a.xml", &a), ("/p/b.xml", &other)], &v3).unwrap_err();
    assert_eq!(kinds(&r), [(2, DiagnosticKind::NotInRecord)]);
}
