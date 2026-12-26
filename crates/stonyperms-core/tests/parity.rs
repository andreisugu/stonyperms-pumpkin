//! Contract test for `docs/parity.md`.
//!
//! The document is generated from `parity.toml` at the repository root. This test
//! renders that source and compares it with the checked-in markdown, so a hand-edited
//! row is a test failure, and it resolves every evidence pointer the source declares,
//! so a claim cannot outlive the code, test, heading, or workflow job it points at.
//!
//! ```text
//! REGENERATE=1 cargo test -p stonyperms-core --test parity
//! ```
//!
//! rewrites the document from the source. Evidence pointers are:
//!
//! * `file:<path>` — the repository path must exist.
//! * `test:<fn>` — `fn <fn>(` must appear in a `.rs` file under `crates/`.
//! * `doc:<path>#<anchor>` — the anchor must match a heading in that file, slugged the
//!   way GitHub slugs one: lowercase, keep letters, digits, spaces, and hyphens, then
//!   turn spaces into hyphens. Headings inside fenced code blocks do not count.
//! * `job:<id>` — a job key under `jobs:` in `.github/workflows/*.yml`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The machine-readable source of truth.
const SOURCE: &str = "parity.toml";
/// The document generated from it.
const DOCUMENT: &str = "docs/parity.md";

/// Header every generated copy carries.
const BANNER: &str = "> **Generated file — do not edit by hand.** Every row below comes from
> [`parity.toml`](../parity.toml), the machine-readable claim list, and
> `cargo test -p stonyperms-core --test parity` fails when this file differs from
> what that source renders or when an evidence pointer stops resolving. Change a
> claim in `parity.toml`, then run
> `REGENERATE=1 cargo test -p stonyperms-core --test parity` to rewrite this file.";

/// The fixed verdict set a claim draws its status from.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Parity,
    Partial,
    Gap,
    Impossible,
}

#[derive(Debug, Deserialize)]
struct Source {
    schema: u32,
    document: Document,
    claims: Vec<Claim>,
    gaps: Vec<Gap>,
    highlights: Vec<Highlight>,
}

#[derive(Debug, Deserialize)]
struct Document {
    title: String,
    intro: String,
    verifying: String,
    status_note: String,
}

#[derive(Debug, Deserialize)]
struct Claim {
    id: String,
    capability: String,
    pumpkin: String,
    siblings: String,
    status: Status,
    assessment: String,
    #[serde(default)]
    note: Option<String>,
    evidence: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Gap {
    id: String,
    number: u32,
    title: String,
    body: String,
    evidence: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Highlight {
    id: String,
    label: String,
    body: String,
    evidence: Vec<String>,
}

#[test]
fn document_matches_its_source() {
    let root = repo_root();
    let source = load(&root);
    let rendered = render(&source);
    let path = root.join(DOCUMENT);

    if regenerating() {
        fs::write(&path, &rendered).expect("could not rewrite docs/parity.md");
        println!("REGENERATE=1: wrote {} from {}", DOCUMENT, SOURCE);
    }

    let checked_in = fs::read_to_string(&path).expect("could not read docs/parity.md");
    assert!(
        checked_in == rendered,
        "docs/parity.md is not what parity.toml renders: {}\n\
         The document is generated; edit parity.toml and run \
         `REGENERATE=1 cargo test -p stonyperms-core --test parity`.",
        first_difference(&rendered, &checked_in),
    );

    println!(
        "{} renders identical to {} ({} claims, {} gaps, {} parity notes)",
        DOCUMENT,
        SOURCE,
        source.claims.len(),
        source.gaps.len(),
        source.highlights.len(),
    );
}

#[test]
fn evidence_pointers_resolve() {
    let root = repo_root();
    let source = load(&root);
    let rust_sources = rust_sources(&root);
    let workflows = workflow_files(&root);

    let mut problems = Vec::new();
    let mut resolved = 0usize;
    for (owner, evidence) in source.evidence() {
        if evidence.is_empty() {
            problems.push(format!(
                "{owner}: no evidence; a claim must point at something"
            ));
            continue;
        }
        for pointer in evidence {
            match resolve(&root, &rust_sources, &workflows, pointer) {
                Ok(()) => resolved += 1,
                Err(why) => problems.push(format!("{owner} {pointer}: {why}")),
            }
        }
    }

    assert!(
        problems.is_empty(),
        "parity.toml has {} evidence pointer(s) that do not resolve:\n  {}",
        problems.len(),
        problems.join("\n  "),
    );
    println!("{resolved} evidence pointers resolve");
}

/// Source-level invariants: one namespace of ids, and cells a table can carry.
#[test]
fn source_is_well_formed() {
    let root = repo_root();
    let source = load(&root);
    let mut problems = Vec::new();
    let mut ids = BTreeSet::new();

    for (kind, id) in source.identifiers() {
        if !ids.insert((kind, id)) {
            problems.push(format!("duplicate id `{id}` in {kind}"));
        }
    }
    for claim in &source.claims {
        let owner = format!("claims[{}]", claim.id);
        if claim.capability.trim().is_empty() {
            problems.push(format!("{owner}: empty capability"));
        }
        for (field, value) in [
            ("capability", &claim.capability),
            ("pumpkin", &claim.pumpkin),
            ("siblings", &claim.siblings),
            ("assessment", &claim.assessment),
        ] {
            if value.contains('|') {
                problems.push(format!(
                    "{owner}: {field} contains `|`, which breaks the table"
                ));
            }
        }
        let note_breaks_the_table = claim.note.as_deref().is_some_and(|note| note.contains('|'));
        if note_breaks_the_table {
            problems.push(format!(
                "{owner}: note contains `|`, which breaks the table"
            ));
        }
    }
    for gap in &source.gaps {
        let owner = format!("gaps[{}]", gap.id);
        if gap.title.trim().is_empty() || gap.body.trim().is_empty() {
            problems.push(format!("{owner}: needs a title and a body"));
        }
    }
    for highlight in &source.highlights {
        let owner = format!("highlights[{}]", highlight.id);
        if highlight.label.trim().is_empty() || highlight.body.trim().is_empty() {
            problems.push(format!("{owner}: needs a label and a body"));
        }
    }

    assert!(
        problems.is_empty(),
        "parity.toml is malformed:\n  {}",
        problems.join("\n  "),
    );

    let count =
        |status: fn(&Status) -> bool| source.claims.iter().filter(|c| status(&c.status)).count();
    println!(
        "{} claims: {} parity, {} partial, {} gap, {} impossible",
        source.claims.len(),
        count(|s| matches!(s, Status::Parity)),
        count(|s| matches!(s, Status::Partial)),
        count(|s| matches!(s, Status::Gap)),
        count(|s| matches!(s, Status::Impossible)),
    );
}

impl Source {
    /// `(owner, evidence)` for every entry that makes a claim.
    fn evidence(&self) -> Vec<(String, &[String])> {
        let mut out = Vec::new();
        for claim in &self.claims {
            out.push((format!("claims[{}]", claim.id), claim.evidence.as_slice()));
        }
        for gap in &self.gaps {
            out.push((format!("gaps[{}]", gap.id), gap.evidence.as_slice()));
        }
        for highlight in &self.highlights {
            out.push((
                format!("highlights[{}]", highlight.id),
                highlight.evidence.as_slice(),
            ));
        }
        out
    }

    /// `(kind, id)` for every entry, so ids stay unique within each list.
    fn identifiers(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        for claim in &self.claims {
            out.push(("claims", claim.id.as_str()));
        }
        for gap in &self.gaps {
            out.push(("gaps", gap.id.as_str()));
        }
        for highlight in &self.highlights {
            out.push(("highlights", highlight.id.as_str()));
        }
        out
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate is two levels below the repository root")
        .to_path_buf()
}

fn regenerating() -> bool {
    matches!(std::env::var("REGENERATE"), Ok(value) if !value.is_empty() && value != "0")
}

fn load(root: &Path) -> Source {
    let text = fs::read_to_string(root.join(SOURCE))
        .unwrap_or_else(|error| panic!("could not read {}: {error}", root.join(SOURCE).display()));
    let source: Source =
        toml::from_str(&text).unwrap_or_else(|error| panic!("{SOURCE} does not parse: {error}"));
    assert_eq!(
        source.schema, 1,
        "{SOURCE} declares schema {}, this test reads schema 1",
        source.schema,
    );
    source
}

/// Renders the document. Every blank line, indent, and cell order here is what the
/// checked-in `docs/parity.md` must contain; nothing is read back from the document.
fn render(source: &Source) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", source.document.title));
    out.push_str(BANNER);
    out.push_str("\n\n");
    out.push_str(block(&source.document.intro));
    out.push_str("\n\n## Matrix\n\n");
    out.push_str("| Capability | Pumpkin (bridge mode) | `stonyperms-java` adapters (bridge mode) | Assessment |\n");
    out.push_str("| :--- | :--- | :--- | :--- |\n");
    for claim in &source.claims {
        let mut assessment = format!("**{}**", claim.assessment);
        if let Some(note) = &claim.note {
            assessment.push(' ');
            assessment.push_str(note);
        }
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            claim.capability, claim.pumpkin, claim.siblings, assessment,
        ));
    }

    out.push_str("\n## Gaps, in the order they matter\n\n");
    for gap in &source.gaps {
        let body = block(&gap.body);
        let mut lines = body.split('\n');
        let first = lines.next().unwrap_or_default();
        out.push_str(&format!("{}. **{}.**", gap.number, gap.title));
        if !first.is_empty() {
            out.push(' ');
            out.push_str(first);
        }
        out.push('\n');
        append_indented(&mut out, lines, "   ");
    }

    out.push_str("\n## What is genuinely at parity\n\n");
    for highlight in &source.highlights {
        let body = block(&highlight.body);
        let mut lines = body.split('\n');
        let first = lines.next().unwrap_or_default();
        out.push_str(&format!("- **{}**: {}", highlight.label, first));
        out.push('\n');
        append_indented(&mut out, lines, "  ");
    }

    out.push_str("\n## Verifying parity yourself\n\n");
    out.push_str(block(&source.document.verifying));
    out.push_str("\n\n## Status note\n\n");
    out.push_str(block(&source.document.status_note));
    out.push('\n');
    out
}

/// Trims the newline a `'''` block leaves at its end, keeping interior blank lines.
fn block(text: &str) -> &str {
    text.trim_end_matches('\n')
}

fn append_indented<'a>(out: &mut String, lines: impl Iterator<Item = &'a str>, indent: &str) {
    for line in lines {
        if !line.is_empty() {
            out.push_str(indent);
            out.push_str(line);
        }
        out.push('\n');
    }
}

fn first_difference(generated: &str, checked_in: &str) -> String {
    for (index, (generated, checked_in)) in generated.lines().zip(checked_in.lines()).enumerate() {
        if generated != checked_in {
            return format!(
                "first difference at line {}:\n  generated:  {generated}\n  checked in: {checked_in}",
                index + 1,
            );
        }
    }
    format!(
        "the generated document has {} lines, the checked-in one {}",
        generated.lines().count(),
        checked_in.lines().count(),
    )
}

fn resolve(
    root: &Path,
    rust_sources: &[PathBuf],
    workflows: &[PathBuf],
    pointer: &str,
) -> Result<(), String> {
    if let Some(path) = pointer.strip_prefix("file:") {
        return if root.join(path).exists() {
            Ok(())
        } else {
            Err("no such file or directory".to_owned())
        };
    }
    if let Some(name) = pointer.strip_prefix("test:") {
        let needle = format!("fn {name}(");
        let mut found = Vec::new();
        for path in rust_sources {
            if fs::read_to_string(path).is_ok_and(|text| text.contains(&needle)) {
                found.push(display(root, path));
            }
        }
        return if found.is_empty() {
            Err(format!("no `{needle}` under crates/"))
        } else {
            Ok(())
        };
    }
    if let Some(rest) = pointer.strip_prefix("doc:") {
        let (path, anchor) = rest
            .split_once('#')
            .ok_or_else(|| "a doc pointer needs a `#anchor`".to_owned())?;
        let file = root.join(path);
        let anchors = heading_anchors(&file)
            .ok_or_else(|| format!("could not read {path} to look for anchor `{anchor}`"))?;
        return if anchors.iter().any(|known| known == anchor) {
            Ok(())
        } else {
            Err(format!(
                "no heading in {path} slugs to `{anchor}` (known: {})",
                anchors.join(", "),
            ))
        };
    }
    if let Some(job) = pointer.strip_prefix("job:") {
        let mut known = Vec::new();
        for path in workflows {
            known.extend(workflow_jobs(path));
        }
        return if known.contains(&job.to_owned()) {
            Ok(())
        } else {
            Err(format!(
                "no job `{job}` under jobs: in .github/workflows/ (known: {})",
                known.join(", "),
            ))
        };
    }
    Err("unknown pointer kind; use file:, test:, doc:, or job:".to_owned())
}

fn display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(root.join("crates"), &mut out, |path| {
        path.extension().is_some_and(|extension| extension == "rs")
    });
    out.sort();
    out
}

fn workflow_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(root.join(".github").join("workflows"), &mut out, |path| {
        path.extension()
            .is_some_and(|extension| extension == "yml" || extension == "yaml")
    });
    out.sort();
    out
}

fn collect(dir: impl AsRef<Path>, out: &mut Vec<PathBuf>, wanted: fn(&Path) -> bool) {
    let dir = dir.as_ref();
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out, wanted);
        } else if wanted(&path) {
            out.push(path);
        }
    }
}

/// Headings of a markdown file, slugged the way GitHub slugs anchors. Fenced code
/// blocks are skipped, so a `#` comment inside a shell snippet is not a heading.
fn heading_anchors(path: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(path).ok()?;
    let mut anchors = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if let Some(heading) = line.strip_prefix('#') {
            let heading = heading.trim_start_matches('#').trim();
            if !heading.is_empty() {
                anchors.push(slug(heading));
            }
        }
    }
    Some(anchors)
}

fn slug(heading: &str) -> String {
    let kept: String = heading
        .to_lowercase()
        .chars()
        .filter(|character| character.is_alphanumeric() || matches!(character, ' ' | '-' | '_'))
        .collect();
    kept.replace(' ', "-")
}

/// Job keys declared under `jobs:` in a workflow file.
fn workflow_jobs(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    let mut in_jobs = false;
    for line in text.lines() {
        if line.starts_with("jobs:") {
            in_jobs = true;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            in_jobs = false;
            continue;
        }
        let Some(indented) = line.strip_prefix("  ") else {
            continue;
        };
        if indented.starts_with(' ') {
            continue;
        }
        if let Some(key) = indented.strip_suffix(':') {
            jobs.push(key.trim().to_owned());
        }
    }
    jobs
}
