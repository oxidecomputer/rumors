//! The tutorial build script's reading of the kv example as prose and chunks
//! of code, its flattening of those chunks into one program, and its rendering
//! of that program as doctest fragments between the prose.
//!
//! The build script compiles the same module, `build/tutorial.rs`; the
//! generated fragments' own doctests check that every prefix of the real
//! example compiles.

#[path = "../build/tutorial.rs"]
mod tutorial;

use std::fs;
use std::path::Path;

use proptest::prelude::*;

use tutorial::{ALLOW_DEAD_CODE, Chunk, Example, Flattened, Part, ROOT};

/// A chunk covering all of the file `file`, whose source is `source`, a test
/// chunk if `test`.
fn chunk(file: &str, source: &str, test: bool) -> Chunk {
    Chunk {
        file: file.to_owned(),
        source: source.to_owned(),
        range: 0..source.len(),
        test,
    }
}

/// Write each `(path, source)` file into `dir`, creating directories as
/// needed.
fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (path, source) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
}

/// Read an example made of `files`, failing the test with the reader's
/// reason if it rejects them.
fn read(files: &[(&str, &str)]) -> Example {
    let dir = tempfile::tempdir().unwrap();
    write_files(dir.path(), files);
    tutorial::example(dir.path()).unwrap_or_else(|error| panic!("{error}"))
}

/// The names of the files that an example's chunks come from, in order.
fn chunk_files(example: &Example) -> Vec<String> {
    example
        .chunks
        .iter()
        .map(|chunk| chunk.file.clone())
        .collect()
}

/// Whole-file chunks with the given files and sources, none of them test
/// chunks.
fn chunks(sources: &[(&str, &str)]) -> Vec<Chunk> {
    sources
        .iter()
        .map(|(name, source)| chunk(name, source, false))
        .collect()
}

/// The flattened chunks of `chunks`, or the flattener's reason for
/// rejecting them.
fn flatten_chunks(chunks: &[Chunk]) -> Result<Vec<Flattened>, String> {
    tutorial::flatten(chunks).map(|program| program.chunks)
}

/// Each chunk's text after flattening `sources`, failing the test with the
/// flattener's reason if it rejects them.
fn flatten(sources: &[(&str, &str)]) -> Vec<String> {
    flatten_chunks(&chunks(sources))
        .unwrap_or_else(|error| panic!("{error}"))
        .into_iter()
        .map(|chunk| chunk.text)
        .collect()
}

/// A flattened chunk other than a test chunk, whose text is `text`.
fn untested(text: &str) -> Flattened {
    Flattened {
        text: text.to_owned(),
        test_copy: None,
    }
}

/// Flattening deletes module declarations, imports that stay inside the
/// crate, visibility on items, fields, and methods, and module docs, and
/// keeps every other byte, comments and formatting included.
#[test]
fn flattening_deletes_module_structure_and_keeps_the_rest() {
    let flattened = flatten(&[
        (
            "shape",
            "//! Shapes.\n\nuse std::fmt;\n\npub(crate) struct Shape {\n    pub(super) sides: u8, // counted\n}\n\nmod area;\n",
        ),
        (
            "shape/area",
            "use super::Shape;\nuse crate::shape::Shape as Same;\n\nimpl Shape {\n    pub(crate) fn area(&self)  ->  u8 {\n        self.sides\n    }\n}\n",
        ),
    ]);
    assert_eq!(
        flattened,
        [
            "use std::fmt;\n\nstruct Shape {\n    sides: u8, // counted\n}",
            "impl Shape {\n    fn area(&self)  ->  u8 {\n        self.sides\n    }\n}",
        ]
    );
}

/// Flattening deletes every `#[rustfmt::skip]`, at any depth: its whole line
/// when it stands alone, and the attribute and the spaces after it when it
/// shares a line with code. Every other attribute stays.
#[test]
fn flattening_deletes_rustfmt_skip_and_keeps_other_attributes() {
    let flattened = flatten(&[(
        ROOT,
        "#[rustfmt::skip]\n#[derive(Debug)]\nstruct A {\n    #[rustfmt::skip] x: u8,\n}\n\nimpl A {\n    #[rustfmt::skip]\n    fn f() {}\n}\n\n#[rustfmt::skip::macros(m)]\nfn main() {}\n",
    )]);
    assert_eq!(
        flattened,
        [
            "#[derive(Debug)]\nstruct A {\n    x: u8,\n}\n\nimpl A {\n    fn f() {}\n}\n\n#[rustfmt::skip::macros(m)]\nfn main() {}"
        ]
    );
}

/// An import of a name an earlier chunk imported from the same path is
/// dropped, and a group that repeats only some names keeps the new ones.
#[test]
fn a_repeated_import_is_dropped_and_a_partial_repeat_keeps_its_new_names() {
    let flattened = flatten(&[
        (
            "a",
            "use std::fs;\nuse tokio::io::{AsyncRead, AsyncWrite};\n\nstruct A;\n",
        ),
        (
            "b",
            "use std::fs::{self, File};\nuse tokio::io::{AsyncWrite, AsyncWriteExt};\nuse tokio::io::AsyncRead;\n\nstruct B;\n",
        ),
    ]);
    assert_eq!(
        flattened[1],
        "use std::fs::File;\nuse tokio::io::AsyncWriteExt;\n\nstruct B;"
    );
}

/// Flattening keeps an import's attributes other than doc comments and
/// `#[rustfmt::skip]`, whether it keeps the import or rewrites it to its new
/// names, and deletes them all along with an import it deletes as a repeat.
///
/// The cases cover every pairing of attribute and fate, with each attribute
/// on its own line or on the import's line.
#[test]
fn an_import_keeps_its_attributes_through_any_rewrite() {
    // Each attribute as written, and what of it the import keeps.
    let attributes = [
        ("/// Prose.\n", ""),
        ("#[rustfmt::skip]\n", ""),
        ("#[rustfmt::skip] ", ""),
        ("#[allow(unused_imports)]\n", "#[allow(unused_imports)]\n"),
        ("#[allow(unused_imports)] ", "#[allow(unused_imports)] "),
    ];
    // Each import, after a chunk that imports `std::fs::File`, and what
    // flattening leaves of it.
    let fates = [
        ("use std::io::Read;", Some("use std::io::Read;")),
        (
            "use std::fs::{File, Metadata};",
            Some("use std::fs::Metadata;"),
        ),
        ("use std::fs::File;", None),
    ];
    for (attribute, kept) in attributes {
        for (import, rewritten) in fates {
            let source = format!("{attribute}{import}\n");
            let flattened = flatten(&[("a", "use std::fs::File;\n"), ("b", &source)]);
            let expected =
                rewritten.map_or(String::new(), |rewritten| format!("{kept}{rewritten}"));
            assert_eq!(flattened[1], expected, "{source:?}");
        }
    }
}

/// A module imported as `self` beside a name an earlier chunk imported keeps
/// just the module, as a plain import of it.
#[test]
fn a_module_imported_as_self_survives_its_repeated_sibling() {
    let flattened = flatten(&[
        ("a", "use axum::extract::State;\n\nstruct A;\n"),
        ("b", "use axum::extract::{self, State};\n\nstruct B;\n"),
    ]);
    assert_eq!(flattened[1], "use axum::extract;\n\nstruct B;");
}

/// The tutorial module imports each name the program imports at the top
/// level from outside the example, once however many chunks import it, under
/// the name the example binds it to, with the crate itself bound to `crate`.
///
/// Imports within the example, through `crate::` or `super::`, give the
/// module nothing.
#[test]
fn the_tutorial_module_imports_each_outside_name_once() {
    let program = tutorial::flatten(&chunks(&[
        (
            "a",
            "use rumors::{self, Version};\nuse std::fs;\nuse tokio::io::{AsyncRead, AsyncWrite as Write};\nuse crate::b::B;\n\nstruct A;\n",
        ),
        (
            "b",
            "use std::fs::{self, File};\nuse tokio::io::AsyncRead;\nuse super::a::A;\n\nstruct B;\n",
        ),
    ]))
    .unwrap_or_else(|error| panic!("{error}"));
    let module = tutorial::imports_module(&program.imports, "rumors");
    let imports: Vec<&str> = module
        .lines()
        .filter(|line| !line.starts_with("//"))
        .collect();
    assert_eq!(
        imports,
        [
            "use crate as rumors;",
            "use tokio::io::AsyncRead;",
            "use std::fs::File;",
            "use rumors::Version;",
            "use tokio::io::AsyncWrite as Write;",
            "use std::fs;",
        ]
    );
}

/// One name bound to two different things anywhere in the program is
/// rejected, whether both are imports or one is an item.
#[test]
fn two_meanings_for_one_name_are_rejected() {
    let imports = flatten_chunks(&chunks(&[
        ("a", "use std::path::Path;\n"),
        ("b", "use axum::extract::Path;\n"),
    ]));
    assert!(matches!(imports, Err(error) if error.contains("`Path`")));

    let item = flatten_chunks(&chunks(&[
        ("a", "struct Path;\n"),
        ("b", "use std::path::Path;\n"),
    ]));
    assert!(matches!(item, Err(error) if error.contains("`Path`")));
}

/// A path that reaches into the crate outside an import is rejected, written
/// directly, inside a macro's arguments, or through one of the example's
/// modules, since flattening deletes the imports such paths rely on.
#[test]
fn a_path_into_the_crate_outside_an_import_is_rejected() {
    for body in [
        "fn f() -> crate::a::A { todo!() }",
        "fn f() { let _ = vec![super::A]; }",
        "fn f() -> shape::Shape { todo!() }",
    ] {
        let source = format!("mod shape;\n\n{body}\n");
        let result = flatten_chunks(&chunks(&[("a", &source), ("a/shape", "struct Shape;\n")]));
        assert!(
            matches!(result, Err(error) if error.contains("inside the crate")),
            "{body}"
        );
    }
}

/// A glob import is rejected, since the names it binds cannot be
/// deduplicated.
#[test]
fn a_glob_import_is_rejected() {
    let result = flatten_chunks(&chunks(&[("a", "use std::io::*;\n")]));
    assert!(matches!(result, Err(error) if error.contains("glob")));
}

/// A test chunk's text shows its tests as written, whatever form their test
/// attributes take, without the imports flattening deletes; its test copy is
/// that text with each test attribute replaced by `#[allow(dead_code)]`.
#[test]
fn a_test_chunk_shows_its_tests_and_its_copy_replaces_each_attribute() {
    for (attribute, copied) in [
        ("#[test]\n", format!("{ALLOW_DEAD_CODE}\n")),
        (
            "#[tokio::test(flavor = \"multi_thread\")]\n",
            format!("{ALLOW_DEAD_CODE}\n"),
        ),
        ("#[test] ", format!("{ALLOW_DEAD_CODE} ")),
    ] {
        let tests = |attribute: &str| {
            format!("{attribute}fn one() {{\n    a();\n}}\n\n{attribute}async fn two() {{}}")
        };
        let source = format!("use std::fs;\nuse super::a;\n\n{}\n", tests(attribute));
        let flattened = flatten_chunks(&[
            chunk("a", "use std::fs;\n\nfn a() {}\n", false),
            chunk("a/tests", &source, true),
        ])
        .unwrap();
        assert_eq!(flattened[0].test_copy, None, "{attribute:?}");
        assert_eq!(flattened[1].text, tests(attribute), "{attribute:?}");
        assert_eq!(
            flattened[1].test_copy,
            Some(tests(&copied)),
            "{attribute:?}"
        );
    }
}

/// A test chunk is rejected if it holds anything but tests and the imports
/// flattening deletes, which the one-file program would put into the reader's
/// non-test build: an import of a new name, or an item that is not a test.
#[test]
fn a_test_chunk_holding_anything_but_tests_is_rejected() {
    for source in [
        "use std::path::Path;\n\n#[test]\nfn checks() {}\n",
        "fn helper() {}\n\n#[test]\nfn checks() {}\n",
        "struct Fixture;\n",
    ] {
        let result = flatten_chunks(&[chunk("tests", source, true)]);
        assert!(
            matches!(&result, Err(error) if error.contains("test chunk")),
            "{source:?}"
        );
    }
}

/// A test outside a test chunk is rejected, since the line count would count
/// it as part of the program.
#[test]
fn a_test_outside_a_test_chunk_is_rejected() {
    let result = flatten_chunks(&chunks(&[(ROOT, "#[test]\nfn checks() {}\n")]));
    assert!(matches!(result, Err(error) if error.contains("`#[cfg(test)]`")));
}

/// `#[cfg(test)]` is rejected anywhere but alone on a module declaration: on
/// an import, a test, any other item, a method, or the whole file, and beside
/// another attribute on a declaration.
#[test]
fn cfg_test_anywhere_but_alone_on_a_module_declaration_is_rejected() {
    for source in [
        "#[cfg(test)]\nuse std::time::Duration;\n",
        "#[cfg(test)]\n#[test]\nfn checks() {}\n",
        "#[cfg(test)]\nfn helper() {}\n",
        "struct A;\n\nimpl A {\n    #[cfg(test)]\n    fn helper() {}\n}\n",
        "#![cfg(test)]\n\nstruct A;\n",
        "#[cfg(test)]\n#[path = \"other.rs\"]\nmod tests;\n",
    ] {
        let result = flatten_chunks(&chunks(&[("a", source)]));
        assert!(
            matches!(&result, Err(error) if error.contains("cfg(test)")),
            "{source:?}"
        );
    }
}

/// Every chunk below a module declared with `#[cfg(test)]` is a test chunk,
/// the module's own and its descendants', and every other chunk is not.
#[test]
fn a_cfg_test_module_and_its_descendants_hold_test_chunks() {
    let example = read(&[
        (
            "main.rs",
            "mod a;\n#[cfg(test)]\nmod tests;\nmod b;\n\nfn main() {}\n",
        ),
        ("a.rs", "struct A;\n"),
        ("tests.rs", "mod nested;\n\n#[test]\nfn checks() {}\n"),
        ("tests/nested.rs", "#[test]\nfn deeper() {}\n"),
        ("b.rs", "struct B;\n"),
    ]);
    let chunks: Vec<(String, bool)> = example
        .chunks
        .into_iter()
        .map(|chunk| (chunk.file, chunk.test))
        .collect();
    let expected = [
        ("a", false),
        ("tests/nested", true),
        ("tests", true),
        ("b", false),
        (ROOT, false),
    ]
    .map(|(file, test)| (file.to_owned(), test));
    assert_eq!(chunks, expected);
}

/// An example's chunks follow source order: each file's items where they
/// stand, and each declared module's chunks where the file declares it.
///
/// A file's items come before its modules when they precede the
/// declarations, between them when they stand between, after them when they
/// follow, on both sides when they stand on both, and not at all when the
/// file has none.
#[test]
fn chunks_follow_source_order_through_module_declarations() {
    let example = read(&[
        (
            "main.rs",
            "mod first;\nmod second;\nmod third;\nmod fourth;\nmod fifth;\n\nfn main() {}\n",
        ),
        ("first.rs", "struct First;\n\nmod a;\nmod b;\n"),
        ("first/a.rs", "struct A;\n"),
        ("first/b.rs", "struct B;\n"),
        ("second.rs", "mod c;\n\nuse c::C;\n\nfn second(_: C) {}\n"),
        ("second/c.rs", "pub(super) struct C;\n"),
        ("third.rs", "mod d;\n"),
        ("third/d.rs", "struct D;\n"),
        ("fourth.rs", "mod e;\n\nstruct Fourth;\n\nmod f;\n"),
        ("fourth/e.rs", "struct E;\n"),
        ("fourth/f.rs", "struct F;\n"),
        ("fifth.rs", "struct Before;\n\nmod g;\n\nstruct After;\n"),
        ("fifth/g.rs", "struct G;\n"),
    ]);
    assert_eq!(
        chunk_files(&example),
        [
            "first", "first/a", "first/b", "second/c", "second", "third/d", "fourth/e", "fourth",
            "fourth/f", "fifth", "fifth/g", "fifth", ROOT
        ]
    );
}

/// A module's prose renders where it is declared, and an item's prose where
/// the item stands, an import's included, so prose and code keep source
/// order.
///
/// A module's prose is its declaration's `///` and then its file's `//!`. The
/// crate root's `//!` never renders, and flattening deletes every doc comment
/// from the code. An import above a documented item ends the fragment before
/// the item's prose, and a documented import opens the fragment after its
/// prose.
#[test]
fn prose_renders_where_its_module_is_declared_and_where_its_item_stands() {
    let example = read(&[
        (
            "main.rs",
            "//! The example alone.\n\n/// # A\nmod a;\n\nuse std::fmt;\n\n/// Main.\nfn main() {}\n",
        ),
        (
            "a.rs",
            "//! Inside a.\n\nstruct A;\n\nuse std::io;\n\n/// ## B\n/// in two lines\nuse std::fs;\n\nstruct B;\n",
        ),
    ]);
    let prose = |text: &str| Part::Prose(text.to_owned());
    assert_eq!(
        example.parts,
        [
            prose("# A"),
            prose("Inside a."),
            Part::Code(0),
            prose("## B\nin two lines"),
            Part::Code(1),
            Part::Code(2),
            prose("Main."),
            Part::Code(3),
        ]
    );
    let texts: Vec<String> = flatten_chunks(&example.chunks)
        .unwrap()
        .into_iter()
        .map(|chunk| chunk.text)
        .collect();
    assert_eq!(
        texts,
        [
            "struct A;\n\nuse std::io;",
            "use std::fs;\n\nstruct B;",
            "use std::fmt;",
            "fn main() {}",
        ]
    );
}

/// Prose drops the indentation every non-blank line of its doc comment
/// shares, and keeps the rest, as rustdoc does: an indented code block stays
/// indented relative to the text around it, and blank lines stay blank.
#[test]
fn prose_drops_only_the_indentation_its_lines_share() {
    let example = read(&[(
        "main.rs",
        "///   Text.\n///\n///       code\nfn main() {}\n",
    )]);
    assert_eq!(
        example.parts[0],
        Part::Prose("Text.\n\n    code".to_owned())
    );
}

/// A doc comment anywhere but on a top-level item is rejected, since its
/// prose would interrupt an item's code: on an associated item, a field, a
/// variant, or an item inside a body.
#[test]
fn a_doc_comment_inside_an_item_is_rejected() {
    for source in [
        "struct A;\n\nimpl A {\n    /// Prose.\n    fn f() {}\n}\n",
        "struct A {\n    /// Prose.\n    x: u8,\n}\n",
        "enum E {\n    /// Prose.\n    V,\n}\n",
        "fn f() {\n    /// Prose.\n    fn g() {}\n}\n",
        "trait T {\n    /// Prose.\n    fn f();\n}\n",
    ] {
        let result = flatten_chunks(&chunks(&[("a", source)]));
        assert!(
            matches!(&result, Err(error) if error.contains("doc comment")),
            "{source:?}"
        );
    }
}

/// Prose in an explicit `#[doc]` attribute, or in a block doc comment whose
/// lines a column of `*` decorates, is rejected, on an item or a module
/// declaration alike.
///
/// rustdoc strips such a column, setting aside a first line that does not
/// start with `*`, so the decorated cases include a block whose text starts
/// on its opening line.
#[test]
fn prose_in_anything_but_plain_doc_comments_is_rejected() {
    for (main, reason) in [
        ("#[doc = \"Prose.\"]\nfn main() {}\n", "line comments"),
        (
            "#[doc = \"Prose.\"]\nmod a;\n\nfn main() {}\n",
            "line comments",
        ),
        ("/**\n * One.\n * Two.\n */\nfn main() {}\n", "decoration"),
        (
            "/** Opening.\n * One.\n * Two.\n */\nfn main() {}\n",
            "decoration",
        ),
        (
            "/*!\n * One.\n * Two.\n */\nmod a;\n\nfn main() {}\n",
            "decoration",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), &[("main.rs", main), ("a.rs", "struct A;\n")]);
        let result = tutorial::example(dir.path());
        assert!(
            matches!(&result, Err(error) if error.contains(reason)),
            "{main:?}"
        );
    }
}

/// A block doc comment's prose is its lines, less a blank opening or closing
/// line, without the indentation they share, and it joins the line comments
/// around it line by line, each run unindented on its own.
///
/// Text on the line that opens or closes a block is prose too, as rustdoc
/// reads it. A line that starts with `*` stays prose when not every line
/// does, so `**bold**` at the start of a line is bold rather than decoration,
/// and so does a one-line block's.
#[test]
fn block_doc_comments_read_as_rustdoc_reads_them() {
    let example = read(&[
        (
            "main.rs",
            "/// # A\nmod a;\n\n/// # Main\n\n/**\n**Bold** start.\n\n    Indented code.\n*/\nfn main() {}\n\n/** Opening text,\nclosing text. */\nstruct B;\n\n/** * One line. */\nstruct C;\n",
        ),
        (
            "a.rs",
            "/*!\n    Inside a,\n    indented.\n    */\n\nstruct A;\n",
        ),
    ]);
    let prose = |text: &str| Part::Prose(text.to_owned());
    assert_eq!(
        example.parts,
        [
            prose("# A"),
            prose("Inside a,\nindented."),
            Part::Code(0),
            prose("# Main\n**Bold** start.\n\n    Indented code."),
            Part::Code(1),
            prose(" Opening text,\nclosing text. "),
            Part::Code(2),
            prose("* One line. "),
            Part::Code(3),
        ]
    );
}

/// The body renders prose as written and each chunk with text as its
/// fragment, skipping a chunk that flattening leaves empty.
///
/// A skipped chunk is left out of later fragments too, so the last chunk with
/// text shows the program complete, with no dead-code allowance or stub
/// `main`.
#[test]
fn the_body_renders_prose_and_skips_empty_chunks() {
    let parts = [
        Part::Prose("Before.".to_owned()),
        Part::Code(0),
        Part::Code(1),
        Part::Prose("Between.".to_owned()),
        Part::Code(2),
        Part::Code(3),
    ];
    let flattened = [
        untested("struct A;"),
        untested(""),
        untested("fn main() {}"),
        untested(""),
    ];
    assert_eq!(
        tutorial::render(&parts, &flattened).unwrap(),
        [
            "\nBefore.\n\n```no_run\n# #![allow(dead_code, unused_imports)]\nstruct A;\n# fn main() {}\n```\n\nBetween.\n\n```no_run\n# struct A;\n#\nfn main() {}\n```\n"
        ]
    );
}

/// Each HTML comment in the prose, mid-text or alone, is a cut: it ends one
/// piece of the rendered tutorial and starts the next, with the code between
/// cuts in the piece it stands in.
#[test]
fn each_cut_divides_the_rendered_tutorial_into_pieces() {
    let parts = [
        Part::Prose("Before <!-- one -->mid<!--\ntwo\n-->after.".to_owned()),
        Part::Code(0),
        Part::Prose("<!---->".to_owned()),
        Part::Code(1),
    ];
    let flattened = [untested("struct A;"), untested("fn main() {}")];
    let pieces = tutorial::render(&parts, &flattened).unwrap();
    assert_eq!(
        pieces,
        [
            "\nBefore ",
            "mid",
            "after.\n\n```no_run\n# #![allow(dead_code, unused_imports)]\nstruct A;\n# fn main() {}\n```\n\n",
            "\n\n```no_run\n# struct A;\n#\nfn main() {}\n```\n",
        ]
    );
}

/// Every HTML comment divides text, whatever it holds and wherever it stands,
/// and a comment never closed is rejected.
#[test]
fn every_html_comment_divides_text() {
    let split = |text| tutorial::split_at_cuts(text).unwrap();
    assert_eq!(split("a<!-- cut -->b"), ["a", "b"]);
    assert_eq!(split("a\n<!--\na note,\nin lines\n-->\nb"), ["a\n", "\nb"]);
    assert_eq!(split("<!----><!-- -- -->"), ["", "", ""]);
    assert_eq!(split("no comment, -->"), ["no comment, -->"]);
    let unclosed = tutorial::split_at_cuts("a<!-- never closed");
    assert!(matches!(unclosed, Err(error) if error.contains("never closes")));
}

/// `src/tutorial.rs` passes the include check exactly when it includes every
/// rendered piece once, in order, at the paths the build script writes them
/// to, and a failure names what it includes.
#[test]
fn the_tutorial_must_include_every_piece_once_in_order() {
    let tutorial = |pieces: &[usize]| -> String {
        pieces
            .iter()
            .map(|&index| {
                format!(
                    "#![doc = include_str!(concat!(env!(\"OUT_DIR\"), \"/{}\"))]\n//! Text between pieces.\n",
                    tutorial::piece_path(index)
                )
            })
            .collect()
    };
    assert!(tutorial::check_includes(&tutorial(&[0, 1, 2]), 3).is_ok());
    assert!(tutorial::check_includes(&tutorial(&[]), 0).is_ok());
    for wrong in [
        &[0, 2][..],
        &[1, 0, 2],
        &[0, 1, 1, 2],
        &[0, 1, 2, 3],
        &[0, 1],
    ] {
        let result = tutorial::check_includes(&tutorial(wrong), 3);
        assert!(
            matches!(&result, Err(error) if error.contains("each once and in order")),
            "{wrong:?}"
        );
    }
}

/// An inline test module reads in place, as a file module would, and its
/// chunks show without the indentation its braces add.
///
/// Its prose, the doc comment on its declaration and then its `//!`, renders
/// where it is declared, its items form test chunks there, and flattening
/// removes the indentation from their text and test copies alike.
#[test]
fn an_inline_test_module_reads_in_place_without_its_indentation() {
    let example = read(&[(
        "main.rs",
        "struct A;\n\n/// Checks.\n#[cfg(test)]\nmod tests {\n    //! Inside.\n\n    use super::A;\n\n    #[test]\n    fn checks() {\n        let _ = A;\n    }\n}\n\nfn main() {}\n",
    )]);
    let prose = |text: &str| Part::Prose(text.to_owned());
    assert_eq!(
        example.parts,
        [
            Part::Code(0),
            prose("Checks."),
            prose("Inside."),
            Part::Code(1),
            Part::Code(2),
        ]
    );
    let tests: Vec<bool> = example.chunks.iter().map(|chunk| chunk.test).collect();
    assert_eq!(tests, [false, true, false]);
    let check = "fn checks() {\n    let _ = A;\n}";
    assert_eq!(
        flatten_chunks(&example.chunks).unwrap(),
        [
            untested("struct A;"),
            Flattened {
                text: format!("#[test]\n{check}"),
                test_copy: Some(format!("{ALLOW_DEAD_CODE}\n{check}")),
            },
            untested("fn main() {}"),
        ]
    );
}

/// An inline module needs no `#[cfg(test)]`: its items render in place as
/// ordinary chunks, and one with no items renders its prose and no code.
#[test]
fn an_inline_module_reads_in_place_and_an_empty_one_renders_prose_alone() {
    let example = read(&[
        (
            "main.rs",
            "mod a;\n\n/// Inner.\nmod inner {\n    struct B;\n}\n\nfn main() {}\n\n/// Closing the root.\nmod __ {}\n",
        ),
        ("a.rs", "struct A;\n\n/// Closing a.\nmod __ {}\n"),
    ]);
    let prose = |text: &str| Part::Prose(text.to_owned());
    assert_eq!(
        example.parts,
        [
            Part::Code(0),
            prose("Closing a."),
            prose("Inner."),
            Part::Code(1),
            Part::Code(2),
            prose("Closing the root."),
        ]
    );
    let tests: Vec<bool> = example.chunks.iter().map(|chunk| chunk.test).collect();
    assert_eq!(tests, [false, false, false]);
    assert_eq!(
        flatten_chunks(&example.chunks).unwrap(),
        [
            untested("struct A;"),
            untested("struct B;"),
            untested("fn main() {}"),
        ]
    );
}

/// Prose on a navigation import renders where the import stands, alone in a
/// module with no code or closing a module after its last item, and
/// flattening deletes the navigation imports with their prose.
#[test]
fn prose_on_a_navigation_import_renders_where_it_stands() {
    let example = read(&[
        ("main.rs", "/// # A\nmod a;\nmod b;\n\nfn main() {}\n"),
        (
            "a.rs",
            "pub use crate as prev;\n/// Alone.\npub use crate::b as next;\n",
        ),
        (
            "b.rs",
            "pub use crate::a as prev;\n\nuse std::fs;\n\nstruct B;\n\n/// Closing.\npub use crate as next;\n",
        ),
    ]);
    let prose = |text: &str| Part::Prose(text.to_owned());
    assert_eq!(
        example.parts,
        [
            prose("# A"),
            Part::Code(0),
            prose("Alone."),
            Part::Code(1),
            Part::Code(2),
            prose("Closing."),
            Part::Code(3),
            Part::Code(4),
        ]
    );
    let texts: Vec<String> = flatten_chunks(&example.chunks)
        .unwrap()
        .into_iter()
        .map(|chunk| chunk.text)
        .collect();
    assert_eq!(
        texts,
        ["", "", "use std::fs;\n\nstruct B;", "", "fn main() {}"]
    );
}

/// The navigation check passes exactly when every module the crate root
/// declares links its neighbors, and a failure names the module at fault.
///
/// A module links its neighbors when it opens with a `prev` import of the
/// module declared before it and closes with a `next` import of the module
/// declared after it, with `crate` past either end of the declarations.
///
/// The check is exhausted over chains of up to three modules, breaking each
/// module's links in each way: a link missing, aimed at the module itself,
/// or standing anywhere but at its end of the file. A module declared inline
/// is rejected, since it has no file to open and close.
#[test]
fn every_module_the_root_declares_must_link_its_neighbors() {
    let target = |names: &[String], index: Option<usize>| {
        index
            .and_then(|index| names.get(index))
            .map_or("crate".to_owned(), |name| format!("crate::{name}"))
    };
    let check = |names: &[String], broken: Option<(usize, usize)>| {
        let dir = tempfile::tempdir().unwrap();
        let declarations: String = names.iter().map(|name| format!("mod {name};\n")).collect();
        let mut files = vec![(
            "main.rs".to_owned(),
            format!("{declarations}\nfn main() {{}}\n"),
        )];
        for (index, name) in names.iter().enumerate() {
            let prev = format!("pub use {} as prev;\n", target(names, index.checked_sub(1)));
            let next = format!("pub use {} as next;\n", target(names, Some(index + 1)));
            let body = "\nstruct S;\n\n";
            let itself = format!("crate::{name}");
            let source = match broken {
                Some((at, way)) if at == index => match way {
                    0 => format!("{body}{next}"),
                    1 => format!("{prev}{body}"),
                    2 => format!("pub use {itself} as prev;\n{body}{next}"),
                    3 => format!("{prev}{body}pub use {itself} as next;\n"),
                    4 => format!("{body}{prev}{next}"),
                    _ => format!("{prev}{next}{body}"),
                },
                _ => format!("{prev}{body}{next}"),
            };
            files.push((format!("{name}.rs"), source));
        }
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        write_files(dir.path(), &files);
        tutorial::check_navigation(dir.path())
    };
    for count in 0..=3 {
        let names: Vec<String> = (0..count).map(|index| format!("m{index}")).collect();
        assert_eq!(check(&names, None), Ok(()), "{count} modules");
        for at in 0..count {
            for way in 0..6 {
                let result = check(&names, Some((at, way)));
                assert!(
                    matches!(&result, Err(error) if error.starts_with(&format!("m{at}: "))),
                    "{count} modules, m{at} broken the {way}th way: {result:?}"
                );
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    write_files(dir.path(), &[("main.rs", "mod m0 {}\n\nfn main() {}\n")]);
    let result = tutorial::check_navigation(dir.path());
    assert!(matches!(&result, Err(error) if error.contains("file of its own")));
}

/// A literal spanning several lines inside an inline module is rejected,
/// since removing the module's indentation would change its value, even when
/// its continuation lines are indented less than the module.
#[test]
fn a_multi_line_literal_in_an_inline_module_is_rejected() {
    for literal in ["\"one\n        two\"", "\"one\ntwo\""] {
        let example = read(&[(
            "main.rs",
            &format!(
                "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn checks() {{\n        let _ = {literal};\n    }}\n}}\n\nfn main() {{}}\n"
            ),
        )]);
        let result = flatten_chunks(&example.chunks);
        assert!(
            matches!(&result, Err(error) if error.contains("literal")),
            "{literal:?}"
        );
    }
}

/// Every fragment but the last allows dead code and unused imports and ends
/// with a hidden `main`, and the last shows its chunk with neither.
#[test]
fn only_prefix_fragments_allow_unused_items_and_stub_main() {
    let flattened = [untested("struct A;"), untested("fn main() {}")];
    let prefix = tutorial::fragment(&flattened, 0).unwrap();
    assert_eq!(
        prefix,
        "\n```no_run\n# #![allow(dead_code, unused_imports)]\nstruct A;\n# fn main() {}\n```\n"
    );
    let last = tutorial::fragment(&flattened, 1).unwrap();
    assert_eq!(last, "\n```no_run\n# struct A;\n#\nfn main() {}\n```\n");
}

/// A chunk line that rustdoc would hide or unescape is rejected, since it
/// would vanish from the fragment the reader sees.
#[test]
fn a_chunk_line_rustdoc_would_hide_is_rejected() {
    for line in ["#", "  # hidden", "## unescaped"] {
        let result = tutorial::fragment(&[untested(line)], 0);
        assert!(result.is_err(), "{line:?}");
    }
}

/// Lines a chunk may hold: anything rustdoc shows as written, which a line
/// without `#` always is.
fn shown_line() -> impl Strategy<Value = String> {
    "[a-z ;{}()]{0,12}"
}

/// Text of one to three shown lines.
fn shown_text() -> impl Strategy<Value = String> {
    prop::collection::vec(shown_line(), 1..4).prop_map(|lines| lines.join("\n"))
}

/// A flattened chunk, a test chunk or not, whose text and test copy are shown
/// lines.
fn flattened_chunk() -> impl Strategy<Value = Flattened> {
    (shown_text(), prop::option::of(shown_text()))
        .prop_map(|(text, test_copy)| Flattened { text, test_copy })
}

proptest! {
    /// Removing a fragment's hidden markers, its `allow` line, and its `main`
    /// stub reproduces the program up to its chunk, then its test copy.
    ///
    /// That is: the code fence holds every chunk's text up to and including
    /// its own, separated by blank lines, and then, for a test chunk, a blank
    /// line and its test copy.
    #[test]
    fn a_fragment_unhidden_is_the_program_up_to_its_chunk_then_its_test_copy(
        flattened in prop::collection::vec(flattened_chunk(), 1..5),
        pick in any::<prop::sample::Index>(),
    ) {
        let index = pick.index(flattened.len());
        let fragment = tutorial::fragment(&flattened, index).unwrap();

        let body: Vec<&str> = fragment
            .strip_prefix("\n```no_run\n").unwrap()
            .strip_suffix("```\n").unwrap()
            .lines()
            .filter(|line| *line != "# #![allow(dead_code, unused_imports)]" && *line != "# fn main() {}")
            .map(|line| line.strip_prefix("# ").unwrap_or(if line == "#" { "" } else { line }))
            .collect();
        let expected: Vec<&str> = flattened[..=index]
            .iter()
            .enumerate()
            .flat_map(|(at, chunk)| {
                let separator = (at < index).then_some("");
                chunk.text.lines().chain(separator)
            })
            .chain(flattened[index].test_copy.iter().flat_map(|copy| std::iter::once("").chain(copy.lines())))
            .collect();
        prop_assert_eq!(body, expected);
    }
}

/// One top-level item of a generated file, with the lines of its doc comment
/// if it has one.
#[derive(Clone, Debug)]
struct Generated {
    /// What the item is.
    kind: Kind,
    /// The lines of the item's doc comment, if it has one.
    doc: Option<Vec<String>>,
}

/// The kind of a generated item.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// An import of a name no other item binds.
    Import,
    /// A struct.
    Definition,
}

impl Generated {
    /// The item's code, given its position in the file, which keeps every
    /// name it binds unique.
    fn code(&self, position: usize) -> String {
        match self.kind {
            Kind::Import => format!("use dep{position}::Name{position};"),
            Kind::Definition => format!("struct S{position};"),
        }
    }
}

/// One line of a doc comment: blank, or words with no space at either end.
fn doc_line() -> impl Strategy<Value = String> {
    prop_oneof![Just(String::new()), "[a-z]([a-z ]{0,8}[a-z])?"]
}

/// An item of a generated file, an import or a definition, either of which
/// may carry a doc comment.
fn generated_item() -> impl Strategy<Value = Generated> {
    (
        prop_oneof![Just(Kind::Import), Just(Kind::Definition)],
        prop::option::of(prop::collection::vec(doc_line(), 1..4)),
    )
        .prop_map(|(kind, doc)| Generated { kind, doc })
}

/// The source of a file holding `items`, each with its doc comment, separated
/// by blank lines.
fn generated_source(items: &[Generated]) -> String {
    let mut source = String::new();
    for (position, item) in items.iter().enumerate() {
        for line in item.doc.iter().flatten() {
            source.push_str(format!("/// {line}").trim_end());
            source.push('\n');
        }
        source.push_str(&item.code(position));
        source.push_str("\n\n");
    }
    source
}

/// The parts and flattened chunk texts a file of `items` should read as,
/// computed from the items alone.
///
/// Each item whose doc comment has a non-blank line splits the code right
/// before itself, with its doc lines as the prose between.
fn expected_reading(items: &[Generated]) -> (Vec<Part>, Vec<String>) {
    let mut parts = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    let mut group: Vec<usize> = Vec::new();
    let flush = |group: &mut Vec<usize>, parts: &mut Vec<Part>, texts: &mut Vec<String>| {
        if group.is_empty() {
            return;
        }
        let mut text = String::new();
        for (at, &position) in group.iter().enumerate() {
            if at > 0 {
                let both_imports = [group[at - 1], position]
                    .iter()
                    .all(|&p| items[p].kind == Kind::Import);
                text.push_str(if both_imports { "\n" } else { "\n\n" });
            }
            text.push_str(&items[position].code(position));
        }
        parts.push(Part::Code(texts.len()));
        texts.push(text);
        group.clear();
    };
    for (position, item) in items.iter().enumerate() {
        if let Some(lines) = &item.doc
            && lines.iter().any(|line| !line.is_empty())
        {
            flush(&mut group, &mut parts, &mut texts);
            parts.push(Part::Prose(lines.join("\n")));
        }
        group.push(position);
    }
    flush(&mut group, &mut parts, &mut texts);
    (parts, texts)
}

proptest! {
    /// Each item's prose, an import's included, splits a file's code right
    /// before the item, and renders between the two chunks.
    ///
    /// The prose leaves no trace in the code: the chunks, flattened, hold
    /// every item in order, with only the blank lines between consecutive
    /// imports deleted.
    ///
    /// A doc comment of blank lines alone carries no prose and splits
    /// nothing, though flattening still deletes it.
    #[test]
    fn prose_splits_the_code_right_before_each_documented_item(
        items in prop::collection::vec(generated_item(), 1..8),
    ) {
        let source = generated_source(&items);
        let example = read(&[("main.rs", &source)]);
        let texts: Vec<String> = flatten_chunks(&example.chunks)
            .unwrap_or_else(|error| panic!("{error}"))
            .into_iter()
            .map(|chunk| chunk.text)
            .collect();
        let (parts, expected_texts) = expected_reading(&items);
        prop_assert_eq!(example.parts, parts);
        prop_assert_eq!(texts, expected_texts);
    }
}
