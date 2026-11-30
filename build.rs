//! Renders the kv example as the tutorial's body, its prose and code
//! fragments, when the `tutorial` feature is on; `build/tutorial.rs` explains
//! how.

#[cfg(feature = "tutorial")]
#[path = "build/tutorial.rs"]
mod tutorial;

/// The name of the fragment showing the example's manifest, which the
/// tutorial includes before its body.
#[cfg(feature = "tutorial")]
const MANIFEST: &str = "Cargo.toml";

/// The name of the tutorial's body: the example's prose and code, in teaching
/// order.
#[cfg(feature = "tutorial")]
const BODY: &str = "body";

/// The file holding the example's manifest. Cargo leaves a subdirectory
/// holding a `Cargo.toml` out of a package, which would drop the example from
/// the published crate, so the manifest goes by another name in the source.
#[cfg(feature = "tutorial")]
const MANIFEST_TEMPLATE: &str = "Cargo.toml.template";

/// The file holding the one-file program's count of non-blank lines outside its
/// tests.
///
/// It holds bare digits with no trailing newline, so the tutorial can include
/// it mid-sentence. Its extension keeps it apart from the `.md` files that
/// `tutorial!` includes.
#[cfg(feature = "tutorial")]
const LINE_COUNT: &str = "lines.txt";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "tutorial")]
    if let Err(error) = generate() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

/// Write the manifest's fragment, the tutorial's body, and the one-file
/// program's line count to `$OUT_DIR/tutorial/kv`.
#[cfg(feature = "tutorial")]
fn generate() -> Result<(), String> {
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};

    let var = |name: &str| env::var(name).map_err(|error| format!("${name}: {error}"));
    let crate_dir = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let example_dir = crate_dir.join("examples/kv");
    for watched in [crate_dir.join("build"), example_dir.clone()] {
        println!("cargo::rerun-if-changed={}", watched.display());
    }

    let example = tutorial::example(&example_dir)?;
    let flattened = tutorial::flatten(&example.chunks)?;
    let out = PathBuf::from(var("OUT_DIR")?).join("tutorial/kv");
    fs::create_dir_all(&out).map_err(|error| format!("creating {}: {error}", out.display()))?;
    let write = |path: &Path, contents: String| {
        fs::write(path, contents).map_err(|error| format!("writing {}: {error}", path.display()))
    };
    write(
        &out.join(format!("{BODY}.md")),
        tutorial::render(&example.parts, &flattened)?,
    )?;
    write(
        &out.join(LINE_COUNT),
        line_count(&example.chunks, &flattened).to_string(),
    )?;

    let template_path = example_dir.join(MANIFEST_TEMPLATE);
    let template = fs::read_to_string(&template_path)
        .map_err(|error| format!("reading {}: {error}", template_path.display()))?;
    write(
        &out.join(format!("{MANIFEST}.md")),
        tutorial::manifest_fragment(&template),
    )
}

/// The number of non-blank lines in the one-file program outside its test
/// chunks, which is every other flattened chunk in order: the `main.rs` a
/// reader holds at the tutorial's end, less the tests only `cargo test` runs.
#[cfg(feature = "tutorial")]
fn line_count(chunks: &[tutorial::Chunk], flattened: &[tutorial::Flattened]) -> usize {
    chunks
        .iter()
        .zip(flattened)
        .filter(|(chunk, _)| !chunk.test)
        .flat_map(|(_, flattened)| flattened.text.lines())
        .filter(|line| !line.trim().is_empty())
        .count()
}
