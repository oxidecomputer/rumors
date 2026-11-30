//! Renders the kv example as the tutorial, its prose and code fragments,
//! when the `tutorial` feature is on; `build/tutorial.rs` explains how.

#[cfg(feature = "tutorial")]
#[path = "build/tutorial.rs"]
mod tutorial;

/// The file holding the example's manifest. Cargo leaves a subdirectory
/// holding a `Cargo.toml` out of a package, which would drop the example from
/// the published crate, so the manifest goes by another name in the source.
#[cfg(feature = "tutorial")]
const MANIFEST_TEMPLATE: &str = "Cargo.toml.template";

/// The marker the tutorial's prose holds where the example's manifest
/// renders, standing on a line of its own.
#[cfg(feature = "tutorial")]
const MANIFEST_MARKER: &str =
    "<!-- Use Cargo.toml.template, in this directory, as your Cargo.toml. -->";

/// The marker the tutorial's prose holds, mid-sentence, where the one-file
/// program's count of non-blank lines outside its tests renders.
#[cfg(feature = "tutorial")]
const LINE_COUNT_MARKER: &str = "<!-- line count -->";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "tutorial")]
    if let Err(error) = generate() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

/// Write the rendered tutorial's pieces to `$OUT_DIR`, replacing any earlier
/// pieces, and check that `src/tutorial.rs` includes every one in order.
#[cfg(feature = "tutorial")]
fn generate() -> Result<(), String> {
    use std::env;
    use std::fs;
    use std::path::PathBuf;

    let var = |name: &str| env::var(name).map_err(|error| format!("${name}: {error}"));
    let crate_dir = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let example_dir = crate_dir.join("examples/kv");
    let tutorial_source = crate_dir.join("src/tutorial.rs");
    for watched in [
        crate_dir.join("build"),
        example_dir.clone(),
        tutorial_source.clone(),
    ] {
        println!("cargo::rerun-if-changed={}", watched.display());
    }

    let example = tutorial::example(&example_dir)?;
    let flattened = tutorial::flatten(&example.chunks)?;
    let template_path = example_dir.join(MANIFEST_TEMPLATE);
    let template = fs::read_to_string(&template_path)
        .map_err(|error| format!("reading {}: {error}", template_path.display()))?;
    let manifest = tutorial::manifest_fragment(&template);
    let lines = line_count(&example.chunks, &flattened).to_string();
    let pieces = tutorial::render(
        &example.parts,
        &flattened,
        &[(MANIFEST_MARKER, &manifest), (LINE_COUNT_MARKER, &lines)],
    )?;

    let out = PathBuf::from(var("OUT_DIR")?);
    let dir = out.join(tutorial::PIECES);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|error| format!("removing {}: {error}", dir.display()))?;
    }
    fs::create_dir_all(&dir).map_err(|error| format!("creating {}: {error}", dir.display()))?;
    for (index, piece) in pieces.iter().enumerate() {
        let path = out.join(tutorial::piece_path(index));
        fs::write(&path, piece).map_err(|error| format!("writing {}: {error}", path.display()))?;
    }

    let tutorial = fs::read_to_string(&tutorial_source)
        .map_err(|error| format!("reading {}: {error}", tutorial_source.display()))?;
    tutorial::check_includes(&tutorial, pieces.len())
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
