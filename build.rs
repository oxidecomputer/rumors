//! Renders the kv example as the tutorial, its prose and code fragments,
//! when the `tutorial` feature is on; `build/tutorial.rs` explains how.

#[cfg(feature = "tutorial")]
#[path = "build/tutorial.rs"]
mod tutorial;

/// The path below `$OUT_DIR` of the one-file program's count of non-blank
/// lines outside its tests, which `src/tutorial.rs` includes at a cut.
#[cfg(feature = "tutorial")]
const LINE_COUNT_PATH: &str = "tutorial/line-count.txt";

/// The path below `$OUT_DIR` of the example's imports, which
/// `src/tutorial.rs` includes so that the tutorial's intra-doc links resolve.
#[cfg(feature = "tutorial")]
const IMPORTS_PATH: &str = "tutorial/imports.rs";

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "tutorial")]
    if let Err(error) = generate() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

/// Render the tutorial into `$OUT_DIR`, checking the example and
/// `src/tutorial.rs` around it.
///
/// It checks that the example's modules link their neighbors, writes the
/// rendered tutorial's pieces, the program's line count, and the program's
/// imports for the tutorial module, replacing any earlier ones, and checks
/// that `src/tutorial.rs` includes every piece in order.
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

    tutorial::check_navigation(&example_dir)?;
    let example = tutorial::example(&example_dir)?;
    let tutorial::FlatProgram {
        chunks: flattened,
        imports,
    } = tutorial::flatten(&example.chunks)?;
    let pieces = tutorial::render(&example.parts, &flattened)?;
    let lines = line_count(&example.chunks, &flattened).to_string();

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
    let path = out.join(LINE_COUNT_PATH);
    fs::write(&path, lines).map_err(|error| format!("writing {}: {error}", path.display()))?;
    let crate_name = var("CARGO_PKG_NAME")?.replace('-', "_");
    let path = out.join(IMPORTS_PATH);
    fs::write(&path, tutorial::imports_module(&imports, &crate_name))
        .map_err(|error| format!("writing {}: {error}", path.display()))?;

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
