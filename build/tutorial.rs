//! Reads the kv example as the tutorial, prose and code in teaching order,
//! flattens its code into one program, and renders each chunk of that program
//! as a code fragment between the prose.
//!
//! The example is an ordinary crate, read in source order: each file's items
//! in the order they stand, descending into each module where its file
//! declares it. Doc comments carry the tutorial's prose, written as `///` or
//! `//!` line comments, or as `/** */` or `/*! */` block comments:
//!
//! - A module's prose is the outer doc comment on its declaration (`///`
//!   above `mod key;`), followed by the inner doc comment (`//!` or `/*!`) at
//!   the top of its file, or just inside its braces for an inline module. It
//!   renders where the module is declared, before any of the module's code.
//!   The crate root's inner doc comment documents the example alone and never
//!   renders, since `src/tutorial.rs` introduces the tutorial.
//! - An item's prose is the outer doc comment on a top-level item, an import
//!   included. It renders where the item stands, so the page shows prose and
//!   code in source order: an import above a documented item ends the
//!   fragment before that item's prose, and an import that should open the
//!   fragment after the prose carries the prose itself.
//!
//! The example's source reads as a sequence of pages, one per module the
//! crate root declares, in declaration order. Each module's file opens with a
//! *navigation import* `pub use crate::previous as prev;` and closes with one
//! `pub use crate::following as next;`, linking it to its neighbors, so an
//! editor's "go to definition" pages through the tutorial; the first module's
//! `prev` and the last module's `next` link to `crate`, the table of contents.
//! [`check_navigation`] holds every module the root declares to linking its
//! neighbors, so the links follow the declarations when modules move.
//! Flattening deletes the navigation imports, so prose on the closing `next`
//! import closes a module with a paragraph after its last item, and prose on
//! either import can stand alone in a module with no code.
//!
//! Every HTML comment in the prose is a *cut*: it divides the rendered
//! tutorial into numbered pieces, which `src/tutorial.rs` includes in order,
//! so that what belongs only to the rendered page can stand between them,
//! such as text about reading the page or a value only the build computes. A
//! cut can fall mid-sentence, and its text, which rustdoc and editors show as
//! nothing, tells the source's reader what the rendered page holds there.
//! [`check_includes`] holds `src/tutorial.rs` to including every piece once,
//! in order, so no piece can go missing from the page.
//!
//! [`flatten`] rejects a doc comment anywhere else (on a field, a variant, an
//! associated item, or an item inside a body), since its prose would interrupt
//! one item's code. [`example`] rejects prose written as an
//! explicit `#[doc]` attribute, or as a block comment decorated with a column
//! of `*`.
//!
//! A module stands in its own file, or inline in its parent's file as
//! `mod name { ... }`. An inline module's items form chunks as a file's do,
//! and their fragments show them without the indentation the module's braces
//! add. Removing that indentation would change the value of a literal
//! spanning several lines, so [`flatten`] rejects one inside an inline module.
//! An inline module with no items renders its prose alone.
//!
//! The prose and the module declarations divide each file into *chunks*: the
//! stretches of its text between one module declaration or prose split and
//! the next. The tutorial presents the program as one file, built up a chunk
//! at a time, so flattening deletes what only the module structure needs:
//! `mod` declarations, imports through `crate::`, `super::`, or `self::`,
//! visibility, doc comments, and imports of names an earlier chunk already
//! imported. Each deletion removes exactly the tokens involved and keeps the
//! rest of the text byte for byte, comments included. A chunk that flattening
//! leaves empty, such as one holding only imports within the crate, renders
//! no fragment.
//! Flattening also deletes the blank lines between consecutive imports, so a
//! chunk's imports read as one block, in the order the source lists them,
//! however its groups were separated for rustfmt, and it deletes every
//! `#[rustfmt::skip]`, which only tells rustfmt how to treat the example's
//! source.
//!
//! Flattening rejects what deletion alone cannot express: a crate-relative
//! path outside an import, a name bound to two different things across the
//! program, or a glob import.
//!
//! A module declared with `#[cfg(test)]`, and every module below it, holds
//! *test chunks*: chunks of test functions, which carry an attribute named
//! `test` such as `#[test]` or `#[tokio::test]`. A test chunk takes its place
//! in teaching order like any other chunk, so the tutorial can show a test
//! right after the code it checks, and its fragment shows the tests as written,
//! attribute included. The program's line count leaves test chunks out.
//! `#[cfg(test)]` itself never reaches the one-file program, since flattening
//! deletes the module declaration that carries it, and [`flatten`] rejects it
//! anywhere else. The one-file program has no test module to hide test code
//! in, so [`flatten`] also rejects anything in a test chunk but its tests and
//! the imports flattening deletes, which would reach the reader's non-test
//! build: an import of new names belongs inside the test that uses it. It
//! rejects a test outside a test chunk too, which the line count would include.
//!
//! Each fragment is a `no_run` doctest whose hidden lines hold every earlier
//! chunk, so the doctests compile every prefix of the program: a chunk that
//! refers to anything in a later chunk fails its own fragment. Rustdoc compiles
//! a fragment without `cfg(test)`, which deletes tests before the compiler
//! checks them, so a test chunk's fragment also hides a copy of the chunk with
//! each test attribute replaced by `#[allow(dead_code)]`: every test compiles
//! against exactly the prefix it appears in.
//!
//! The prose names items as the example's code does, but the rendered page
//! documents a module of the library, where neither the library's own name
//! nor the example's imports are in scope. [`flatten`] therefore also returns
//! the program's top-level imports from outside the example, and
//! [`imports_module`] renders them, with the library's name bound to `crate`,
//! for `src/tutorial.rs` to include, so each intra-doc link in the prose
//! resolves on the page as it does in the example.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Range;
use std::path::Path;
use std::ptr;

use proc_macro2::{LineColumn, Span, TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{
    AttrStyle, Attribute, Expr, ExprLit, ImplItem, Item, ItemFn, ItemMod, ItemUse, Lit, Meta,
    UseTree, Visibility,
};

/// The name of the chunk that holds the crate root's own items.
pub const ROOT: &str = "main";

/// The attribute that replaces each test attribute in the copy of a test chunk
/// that its fragment hides, so that a build without `cfg(test)` keeps the tests
/// and checks them.
pub const ALLOW_DEAD_CODE: &str = "#[allow(dead_code)]";

/// The example read in teaching order: its chunks of code, and the tutorial,
/// which interleaves prose with those chunks.
pub struct Example {
    /// Every chunk of the example, in teaching order.
    pub chunks: Vec<Chunk>,
    /// The tutorial's parts, in the order they render.
    pub parts: Vec<Part>,
}

/// One part of the tutorial.
#[derive(Debug, PartialEq)]
pub enum Part {
    /// Markdown prose, from a doc comment.
    Prose(String),
    /// The code of the chunk at this index of [`Example::chunks`].
    Code(usize),
}

/// One chunk of the example: a stretch of one file's text between module
/// declarations and prose splits.
pub struct Chunk {
    /// The name of the chunk's file: its path below the example's directory
    /// without the `.rs` extension (`node/seed`, or `node` for `node.rs`), or
    /// [`ROOT`] for `main.rs`.
    pub file: String,
    /// The file's complete source text.
    pub source: String,
    /// The byte range of `source` the chunk covers, which holds whole items
    /// and never part of one.
    pub range: Range<usize>,
    /// Whether the chunk is a test chunk: one inside a module declared with
    /// `#[cfg(test)]`, directly or through an ancestor.
    pub test: bool,
}

/// Read the example at `dir` in teaching order.
pub fn example(dir: &Path) -> Result<Example, String> {
    let mut example = Example {
        chunks: Vec::new(),
        parts: Vec::new(),
    };
    example.read(dir, None, false)?;
    Ok(example)
}

/// Where a run of items being read stands: its module and the file that
/// holds it.
struct Place<'a> {
    /// The example's directory.
    dir: &'a Path,
    /// The module's path below the crate root (`node`, or `node/tests` for an
    /// inline module inside `node.rs`), or `None` for the root itself.
    module: Option<&'a str>,
    /// The name of the file holding the items, as [`Chunk::file`] gives it.
    file: &'a str,
    /// The file's lines.
    lines: &'a Lines<'a>,
}

impl Example {
    /// Add the parts of the file module at `module` (a path below the crate
    /// root, or `None` for the root itself), as test chunks if `test`.
    ///
    /// The module's `//!` prose comes first, unless it is the root, and then
    /// the parts of its items.
    fn read(&mut self, dir: &Path, module: Option<&str>, test: bool) -> Result<(), String> {
        let (file, path) = match module {
            None => (ROOT.to_owned(), dir.join("main.rs")),
            Some(module) => (module.to_owned(), dir.join(format!("{module}.rs"))),
        };
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        let parsed = parse(&source, &file)?;
        let lines = Lines::new(&source);
        let module_prose = prose(&parsed.attrs, &lines, &file)?;
        if module.is_some() {
            self.prose(module_prose);
        }
        let start = after_inner_attributes(&parsed.attrs, &lines).unwrap_or(0);
        let place = Place {
            dir,
            module,
            file: &file,
            lines: &lines,
        };
        self.read_items(&place, &parsed.items, start..source.len(), test)
    }

    /// Add the parts of `items`, the items of one module standing in `range`
    /// of their file, as test chunks if `test`.
    ///
    /// Each item adds its prose and its code in source order, and each module
    /// declaration adds its prose and then the declared module's parts, read
    /// from its file or from between its braces.
    fn read_items(
        &mut self,
        place: &Place,
        items: &[Item],
        range: Range<usize>,
        test: bool,
    ) -> Result<(), String> {
        let Place {
            dir,
            module,
            file,
            lines,
        } = *place;
        let source = lines.source;
        let mut declarations = declared_modules(items, file)?.into_iter();
        let mut start = range.start;
        for item in items {
            match item {
                Item::Mod(declaration) => {
                    let Declaration {
                        name,
                        test: cfg_test,
                    } = declarations
                        .next()
                        .expect("`declared_modules` returns one declaration per module item");
                    let declared = lines
                        .whole_lines(declaration.to_token_stream(), String::new())
                        .range;
                    let (inner, outer): (Vec<Attribute>, Vec<Attribute>) = declaration
                        .attrs
                        .iter()
                        .cloned()
                        .partition(|attribute| matches!(attribute.style, AttrStyle::Inner(_)));
                    self.chunk(file, source, start..declared.start, test);
                    self.prose(prose(&outer, lines, file)?);
                    let child = match module {
                        None => name,
                        Some(module) => format!("{module}/{name}"),
                    };
                    match &declaration.content {
                        None => self.read(dir, Some(&child), test || cfg_test)?,
                        Some((braces, nested)) => {
                            let open = lines.offset(braces.span.open().end());
                            let close = lines.boundary(lines.offset(braces.span.close().start()));
                            self.prose(prose(&inner, lines, file)?);
                            let begin = after_inner_attributes(&inner, lines).unwrap_or(open);
                            let place = Place {
                                module: Some(&child),
                                ..*place
                            };
                            self.read_items(&place, nested, begin..close, test || cfg_test)?;
                        }
                    }
                    start = declared.end;
                }
                item => {
                    let Some(text) = prose(item_attributes(item), lines, file)? else {
                        continue;
                    };
                    let split = lines.boundary(lines.range(item.to_token_stream()).start);
                    self.chunk(file, source, start..split, test);
                    self.parts.push(Part::Prose(text));
                    start = split;
                }
            }
        }
        self.chunk(file, source, start..range.end, test);
        Ok(())
    }

    /// Add `prose`, if there is any.
    fn prose(&mut self, prose: Option<String>) {
        self.parts.extend(prose.map(Part::Prose));
    }

    /// Add the chunk of `file` covering `range`, unless that range holds
    /// nothing but whitespace.
    fn chunk(&mut self, file: &str, source: &str, range: Range<usize>, test: bool) {
        if source[range.clone()].trim().is_empty() {
            return;
        }
        self.parts.push(Part::Code(self.chunks.len()));
        self.chunks.push(Chunk {
            file: file.to_owned(),
            source: source.to_owned(),
            range,
            test,
        });
    }
}

/// The end of the whole lines of the last inner attribute among
/// `attributes`, or `None` if they hold none.
fn after_inner_attributes(attributes: &[Attribute], lines: &Lines) -> Option<usize> {
    attributes
        .iter()
        .filter(|attribute| matches!(attribute.style, AttrStyle::Inner(_)))
        .map(|attribute| {
            lines
                .whole_lines(attribute.to_token_stream(), String::new())
                .range
                .end
        })
        .max()
}

/// The indentation, counted in spaces and tabs, that every non-blank line of
/// `lines` shares, or `None` if every line is blank.
fn shared_indentation<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.chars()
                .take_while(|character| matches!(character, ' ' | '\t'))
                .count()
        })
        .min()
}

/// `text` with its first `indentation` characters removed from each line,
/// which removes only spaces and tabs when `indentation` is at most the
/// text's [`shared_indentation`]; a blank line shorter than that becomes
/// empty.
fn unindent(text: &str, indentation: usize) -> String {
    text.split('\n')
        .map(|line| line.chars().skip(indentation).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The prose of the doc comments among `attributes`, or `None` if they hold
/// none but blank lines.
///
/// A run of `///` or `//!` line comments contributes one line of prose per
/// comment. A `/** */` or `/*! */` block comment contributes its lines, less
/// an opening or closing line that holds nothing but whitespace. Each run and
/// each block drops the indentation, in
/// spaces and tabs, that its non-blank lines share, which for a run of line
/// comments is usually the one space after each marker; the pieces then join
/// line by line, as rustdoc joins them.
fn prose(attributes: &[Attribute], lines: &Lines, file: &str) -> Result<Option<String>, String> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut in_line_run = false;
    for attribute in attributes.iter().filter(|attribute| is_doc(attribute)) {
        let at = lines.range(attribute.to_token_stream()).start;
        let written = &lines.source[at..];
        let line_comment = written.starts_with("///") || written.starts_with("//!");
        let block_comment = written.starts_with("/**") || written.starts_with("/*!");
        let value = match &attribute.meta {
            Meta::NameValue(pair) if line_comment || block_comment => match &pair.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(value),
                    ..
                }) => value.value(),
                _ => unreachable!("a doc comment's value is a string literal"),
            },
            _ => {
                return Err(format!(
                    "{file}: write documentation as `///` or `//!` line comments, or as \
                     `/** */` or `/*! */` block comments, which the tutorial renders as \
                     prose"
                ));
            }
        };
        if line_comment {
            if !in_line_run {
                groups.push(Vec::new());
                in_line_run = true;
            }
            groups
                .last_mut()
                .expect("a run of line comments has a group")
                .push(value);
        } else {
            in_line_run = false;
            groups.push(block_lines(&value, file)?);
        }
    }
    let pieces: Vec<String> = groups
        .iter()
        .filter_map(|group| {
            let text = group.join("\n");
            shared_indentation(text.split('\n')).map(|shared| unindent(&text, shared))
        })
        .collect();
    Ok((!pieces.is_empty()).then(|| pieces.join("\n")))
}

/// The lines of prose a block doc comment whose text is `value` holds.
///
/// As rustdoc does, the prose drops the line that opens the comment and the
/// line that closes it when they hold nothing but whitespace, and keeps any
/// text they hold. rustdoc also strips a column of `*` that decorates every
/// line of a block comment spanning several lines, setting aside a first line
/// that does not start with `*`, so a block decorated that way is rejected
/// rather than read two ways.
fn block_lines(value: &str, file: &str) -> Result<Vec<String>, String> {
    let mut lines: Vec<&str> = value.split('\n').collect();
    if lines.len() > 1 && lines[0].trim().is_empty() {
        lines.remove(0);
    }
    if lines.len() > 1 && lines.last().is_some_and(|last| last.trim().is_empty()) {
        lines.pop();
    }
    let star_column = |line: &&str| {
        let indentation = line
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .count();
        (line.chars().nth(indentation) == Some('*')).then_some(indentation)
    };
    let decoratable = match lines.split_first() {
        _ if !value.contains('\n') => &[][..],
        Some((first, rest)) if star_column(first).is_none() => rest,
        _ => lines.as_slice(),
    };
    let mut columns = decoratable.iter().map(star_column);
    if let Some(Some(column)) = columns.next()
        && columns.all(|other| other == Some(column))
    {
        return Err(format!(
            "{file}: every line of this block doc comment starts with `*`, which rustdoc \
             strips as decoration; write the lines undecorated"
        ));
    }
    Ok(lines.into_iter().map(str::to_owned).collect())
}

/// Whether `attribute` is documentation: a doc comment, or the `#[doc = ...]`
/// attribute it stands for.
fn is_doc(attribute: &Attribute) -> bool {
    matches!(&attribute.meta, Meta::NameValue(pair) if pair.path.is_ident("doc"))
}

/// The direction and target of `item` if it has the form of a navigation
/// import, `use path as prev;` or `use path as next;`: `("prev", "crate::table")`
/// for `pub use crate::table as prev;`.
fn link(item: &Item) -> Option<(String, String)> {
    let Item::Use(import) = item else {
        return None;
    };
    let mut path = Vec::new();
    let mut tree = &import.tree;
    loop {
        match tree {
            UseTree::Path(segment) => {
                path.push(segment.ident.to_string());
                tree = &segment.tree;
            }
            UseTree::Rename(rename) if rename.rename == "prev" || rename.rename == "next" => {
                path.push(rename.ident.to_string());
                return Some((rename.rename.to_string(), path.join("::")));
            }
            _ => return None,
        }
    }
}

/// Check that every module the example at `dir` declares in its crate root
/// links its neighbors with navigation imports.
///
/// A module links its neighbors when its file's first item is `pub use
/// <previous> as prev;` and its last is `pub use <following> as next;`, where
/// the neighbors are the modules declared just before and after it, or
/// `crate` past either end of the declarations.
pub fn check_navigation(dir: &Path) -> Result<(), String> {
    let read = |name: &str| {
        let path = dir.join(format!("{name}.rs"));
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        parse(&source, name)
    };
    let root = read(ROOT)?;
    let modules: Vec<&ItemMod> = root
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Mod(module) => Some(module),
            _ => None,
        })
        .collect();
    let target = |module: Option<&&ItemMod>| {
        module.map_or("crate".to_owned(), |module| {
            format!("crate::{}", module.ident)
        })
    };
    for (index, module) in modules.iter().enumerate() {
        let name = module.ident.to_string();
        if module.content.is_some() {
            return Err(format!(
                "{ROOT}: `mod {name}` must stand in a file of its own, which opens and \
                 closes with navigation imports"
            ));
        }
        let items = read(&name)?.items;
        let previous = target(index.checked_sub(1).and_then(|index| modules.get(index)));
        let following = target(modules.get(index + 1));
        for (end, item, direction, target) in [
            ("first", items.first(), "prev", previous),
            ("last", items.last(), "next", following),
        ] {
            if item.and_then(link) != Some((direction.to_owned(), target.clone())) {
                return Err(format!(
                    "{name}: its {end} item must be `pub use {target} as {direction};`, \
                     linking the module {ROOT}.rs declares {} it",
                    if direction == "prev" {
                        "before"
                    } else {
                        "after"
                    }
                ));
            }
        }
    }
    Ok(())
}

/// The outer attributes of a top-level item, doc comments included.
fn item_attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::ExternCrate(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::ForeignMod(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::TraitAlias(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

/// Whether a path starting at `segment` stays inside the crate.
fn is_relative_start<S: AsRef<str>>(segment: &str, modules: &[S]) -> bool {
    matches!(segment, "crate" | "super" | "self")
        || modules.iter().any(|module| module.as_ref() == segment)
}

/// One module a file declares.
struct Declaration {
    /// The module's name.
    name: String,
    /// Whether the declaration carries `#[cfg(test)]`, making the module and
    /// every module below it hold test chunks.
    test: bool,
}

/// The modules `items` declare, in declaration order.
///
/// A declaration may carry doc comments and one `#[cfg(test)]`, and no other
/// attribute. It declares a file module (`mod name;`) or an inline module
/// (`mod name { ... }`).
fn declared_modules(items: &[Item], name: &str) -> Result<Vec<Declaration>, String> {
    let mut modules = Vec::new();
    for item in items {
        if let Item::Mod(module) = item {
            let mut test = false;
            for attribute in module.attrs.iter().filter(|attribute| !is_doc(attribute)) {
                if test || !is_cfg_test(attribute) {
                    return Err(format!(
                        "{name}: `mod {}` may carry doc comments and one `#[cfg(test)]`, \
                         and no other attribute",
                        module.ident
                    ));
                }
                test = true;
            }
            modules.push(Declaration {
                name: module.ident.to_string(),
                test,
            });
        }
    }
    Ok(modules)
}

/// Parse `source` as a Rust file, naming `name` in any error.
fn parse(source: &str, name: &str) -> Result<syn::File, String> {
    syn::parse_file(source).map_err(|error| format!("{name}: {error}"))
}

/// One chunk as it appears in the one-file program.
#[derive(Clone, Debug, PartialEq)]
pub struct Flattened {
    /// The chunk's text, which its fragment shows.
    pub text: String,
    /// For a test chunk, its text with each test attribute replaced by
    /// [`ALLOW_DEAD_CODE`], which its fragment hides after the text; `None`
    /// for any other chunk.
    pub test_copy: Option<String>,
}

/// The one-file program: its chunks, flattened, and the imports it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct FlatProgram {
    /// Every chunk, flattened, in the same order as the chunks given to
    /// [`flatten`].
    pub chunks: Vec<Flattened>,
    /// Every name the program imports at the top level from outside the
    /// example, once each, in order of the name.
    pub imports: Vec<Import>,
}

/// One name the one-file program imports from outside the example.
#[derive(Clone, Debug, PartialEq)]
pub struct Import {
    /// The imported item's path, such as `std::collections::BTreeMap`.
    pub path: String,
    /// The name the import binds the item to.
    pub binding: String,
}

/// Flatten every chunk, in the same order as `chunks`, and collect the
/// program's imports.
pub fn flatten(chunks: &[Chunk]) -> Result<FlatProgram, String> {
    let mut program = Program::default();
    for chunk in chunks {
        let file = parse(&chunk.source, &chunk.file)?;
        program.modules.extend(
            declared_modules(&file.items, &chunk.file)?
                .into_iter()
                .map(|module| module.name),
        );
    }
    let chunks = chunks
        .iter()
        .map(|chunk| program.flatten(chunk))
        .collect::<Result<_, _>>()?;
    let imports = program
        .imports
        .into_iter()
        .map(|(binding, (path, _))| Import { path, binding })
        .collect();
    Ok(FlatProgram { chunks, imports })
}

/// The Rust source of the imports that give the tutorial module the names
/// the example's code has, so the prose's intra-doc links resolve on the
/// rendered page as they do in the example.
///
/// The example depends on the crate named `crate_name`, which the page
/// documents from inside, so the source binds that name to `crate` and
/// leaves out an import of the crate itself.
pub fn imports_module(imports: &[Import], crate_name: &str) -> String {
    let mut out = format!(
        "// The kv example's top-level imports from outside it, which the tutorial\n\
         // build script writes for `src/tutorial.rs`.\n\
         use crate as {crate_name};\n"
    );
    for Import { path, binding } in imports {
        if path == crate_name {
            continue;
        }
        if path.rsplit("::").next() == Some(binding.as_str()) {
            out.push_str(&format!("use {path};\n"));
        } else {
            out.push_str(&format!("use {path} as {binding};\n"));
        }
    }
    out
}

/// What the one-file program has bound so far, for deduplicating imports and
/// detecting collisions.
#[derive(Default)]
struct Program {
    /// Every module the example declares, whose paths flattening deletes.
    modules: BTreeSet<String>,
    /// Each imported name, with the path it imports and the chunk that
    /// imported it first.
    imports: BTreeMap<String, (String, String)>,
    /// Each name an item defines, with the chunk that defines it.
    items: BTreeMap<String, String>,
}

impl Program {
    /// Flatten one chunk, binding its new names.
    ///
    /// Every edit falls inside the chunk's range: an edit of an item stays
    /// within the item's lines, and a chunk holds whole items, and the whole
    /// lines of any inner attribute it covers.
    ///
    /// A chunk inside an inline module loses the indentation the module's
    /// braces give all its lines.
    fn flatten(&mut self, chunk: &Chunk) -> Result<Flattened, String> {
        let file = parse(&chunk.source, &chunk.file)?;
        let lines = Lines::new(&chunk.source);
        let inside = |tokens: TokenStream| chunk.range.contains(&lines.range(tokens).start);
        let (items, inline) = items_in(&file.items, &chunk.range, &lines);
        let mut edits = Vec::new();
        let mut test_attributes = Vec::new();

        for attribute in &file.attrs {
            if is_cfg_test(attribute) {
                return Err(cfg_test_outside_a_declaration(chunk));
            }
            if let AttrStyle::Inner(_) = attribute.style
                && inside(attribute.to_token_stream())
            {
                edits.push(lines.whole_lines(attribute.to_token_stream(), String::new()));
            }
        }
        for attribute in rustfmt_skips(&items) {
            edits.push(lines.attribute(attribute));
        }
        for pair in items.windows(2) {
            if let [Item::Use(above), Item::Use(below)] = pair {
                edits.extend(lines.blank_lines_between(above, below));
            }
        }
        for &item in &items {
            match item {
                Item::Mod(module) => {
                    if module.content.is_some() {
                        return Err(format!(
                            "{}: `mod {}` is inline, so its items form chunks of their \
                             own and a chunk cannot hold it",
                            chunk.file, module.ident
                        ));
                    }
                    edits.push(lines.whole_lines(module.to_token_stream(), String::new()));
                }
                Item::Use(import) => {
                    if import.attrs.iter().any(is_cfg_test) {
                        return Err(cfg_test_outside_a_declaration(chunk));
                    }
                    let replacement = self.import(chunk, &import.tree)?;
                    if chunk.test && replacement.as_deref() != Some("") {
                        return Err(format!(
                            "{}: this test chunk imports names no earlier chunk imports, \
                             which would reach the reader's non-test build; import them \
                             inside the test that uses them",
                            chunk.file
                        ));
                    }
                    // A deleted import takes all its attributes with it. Any
                    // other import loses only its doc comments and
                    // `#[rustfmt::skip]`, and a rewrite replaces just the
                    // import after its attributes, so the rest stay on it.
                    if replacement.as_deref() == Some("") {
                        edits.push(lines.whole_lines(import.to_token_stream(), String::new()));
                        continue;
                    }
                    edits.extend(
                        import
                            .attrs
                            .iter()
                            .filter(|attribute| is_doc(attribute) || is_rustfmt_skip(attribute))
                            .map(|attribute| lines.attribute(attribute)),
                    );
                    match replacement {
                        Some(replacement) => {
                            let bare = ItemUse {
                                attrs: Vec::new(),
                                ..import.clone()
                            };
                            edits.push(lines.whole_lines(bare.to_token_stream(), replacement));
                        }
                        None if !matches!(import.vis, Visibility::Inherited) => {
                            edits.push(lines.visibility(&import.vis));
                        }
                        None => {}
                    }
                }
                item => {
                    self.define(chunk, item)?;
                    self.reject_crate_paths(chunk, item)?;
                    reject_cfg_test(chunk, item)?;
                    reject_nested_docs(chunk, item)?;
                    edits.extend(
                        item_attributes(item)
                            .iter()
                            .filter(|attribute| is_doc(attribute))
                            .map(|attribute| lines.attribute(attribute)),
                    );
                    edits.extend(visibilities(item).map(|vis| lines.visibility(vis)));
                    let attribute = match item {
                        Item::Fn(function) => test_attribute(function),
                        _ => None,
                    };
                    match (attribute, chunk.test) {
                        (Some(attribute), true) => {
                            test_attributes.push(lines.whole_lines(
                                attribute.to_token_stream(),
                                ALLOW_DEAD_CODE.to_owned(),
                            ))
                        }
                        (None, false) => {}
                        (None, true) => {
                            return Err(format!(
                                "{}: a test chunk holds only tests and the imports \
                                 flattening deletes; anything else would reach the \
                                 reader's non-test build",
                                chunk.file
                            ));
                        }
                        (Some(_), false) => {
                            return Err(format!(
                                "{}: a test belongs in a module declared with \
                                 `#[cfg(test)]`",
                                chunk.file
                            ));
                        }
                    }
                }
            }
        }

        if inline && items.iter().any(|item| spans_lines(item.to_token_stream())) {
            return Err(format!(
                "{}: a literal spanning several lines inside an inline module would \
                 change when the tutorial removes the module's indentation",
                chunk.file
            ));
        }
        let text = tidy(&apply(&chunk.source, &chunk.range, &edits));
        let indentation = shared_indentation(text.split('\n')).unwrap_or(0);
        let text = unindent(&text, indentation);
        let test_copy = chunk.test.then(|| {
            let copy = tidy(&apply(
                &chunk.source,
                &chunk.range,
                edits.iter().chain(&test_attributes),
            ));
            unindent(&copy, indentation)
        });
        Ok(Flattened { text, test_copy })
    }

    /// Bind the names an import introduces, returning what replaces the
    /// import in the one-file program.
    ///
    /// It returns nothing if every name is new and so the import stays as
    /// written, the new names alone if only some are, and an empty text if none
    /// are or the import stays inside the crate.
    fn import(&mut self, chunk: &Chunk, tree: &UseTree) -> Result<Option<String>, String> {
        let mut leaves = Vec::new();
        collect_leaves(tree, &mut Vec::new(), &mut leaves, &chunk.file)?;
        let mut kept = Vec::new();
        for leaf in &leaves {
            if is_relative_start(&leaf.path[0], &self.modules.iter().collect::<Vec<_>>()) {
                continue;
            }
            let path = leaf.path.join("::");
            if let Some(chunk_defining) = self.items.get(&leaf.binding) {
                return Err(format!(
                    "{}: importing `{path}` as `{}` collides with the item `{}` in {chunk_defining}",
                    chunk.file, leaf.binding, leaf.binding
                ));
            }
            match self.imports.get(&leaf.binding) {
                Some((earlier, _)) if *earlier == path => {}
                Some((earlier, importer)) => {
                    return Err(format!(
                        "{}: `{}` imports `{path}`, but {importer} already imports `{earlier}` \
                         under that name; qualify one of them in the source",
                        chunk.file, leaf.binding
                    ));
                }
                None => {
                    self.imports
                        .insert(leaf.binding.clone(), (path, chunk.file.clone()));
                    kept.push(leaf);
                }
            }
        }
        if kept.len() == leaves.len() {
            return Ok(None);
        }
        Ok(Some(print_imports(&kept)))
    }

    /// Bind the name `item` defines, rejecting a name already bound.
    fn define(&mut self, chunk: &Chunk, item: &Item) -> Result<(), String> {
        let Some(name) = defined_name(item) else {
            return Ok(());
        };
        if let Some((path, importer)) = self.imports.get(&name) {
            return Err(format!(
                "{}: the item `{name}` collides with `{path}`, which {importer} imports",
                chunk.file
            ));
        }
        if let Some(other) = self.items.insert(name.clone(), chunk.file.clone()) {
            return Err(format!(
                "{}: the item `{name}` collides with the item of that name in {other}",
                chunk.file
            ));
        }
        Ok(())
    }
}

/// The items whose first token stands in `range`: items of `items`, or of
/// the inline module among them, at any depth, whose braces enclose `range`;
/// and whether they come from an inline module.
fn items_in<'a>(
    mut items: &'a [Item],
    range: &Range<usize>,
    lines: &Lines,
) -> (Vec<&'a Item>, bool) {
    let mut inline = false;
    loop {
        let inside: Vec<&Item> = items
            .iter()
            .filter(|item| range.contains(&lines.range(item.to_token_stream()).start))
            .collect();
        if !inside.is_empty() {
            return (inside, inline);
        }
        let enclosing = items.iter().find_map(|item| match item {
            Item::Mod(ItemMod {
                content: Some((braces, nested)),
                ..
            }) if lines.offset(braces.span.open().end()) <= range.start
                && range.end <= lines.offset(braces.span.close().end()) =>
            {
                Some(nested.as_slice())
            }
            _ => None,
        });
        match enclosing {
            Some(nested) => {
                items = nested;
                inline = true;
            }
            None => return (inside, inline),
        }
    }
}

/// Whether any literal in `tokens`, searching groups, spans several lines.
fn spans_lines(tokens: TokenStream) -> bool {
    let mut pending = vec![tokens];
    while let Some(tokens) = pending.pop() {
        for token in tokens {
            match token {
                TokenTree::Literal(literal) => {
                    let span = literal.span();
                    if span.start().line != span.end().line {
                        return true;
                    }
                }
                TokenTree::Group(group) => pending.push(group.stream()),
                _ => {}
            }
        }
    }
    false
}

/// Rewrite token-stream spacing (`a :: b :: { C , D }`) as source spacing
/// (`a::b::{C, D}`).
fn normalize_tree(text: &str) -> String {
    text.replace(" :: ", "::")
        .replace(":: ", "::")
        .replace(" ::", "::")
        .replace("{ ", "{")
        .replace(" }", "}")
        .replace(" ,", ",")
}

/// One name an import binds.
struct Leaf {
    /// The path of the imported item, `self` resolved to its module.
    path: Vec<String>,
    /// The name the import binds the item to.
    binding: String,
    /// Whether the import named the module as `self` inside a group.
    is_self: bool,
}

/// Collect every name `tree` binds below `prefix`.
fn collect_leaves(
    tree: &UseTree,
    prefix: &mut Vec<String>,
    leaves: &mut Vec<Leaf>,
    chunk: &str,
) -> Result<(), String> {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect_leaves(&path.tree, prefix, leaves, chunk)?;
            prefix.pop();
        }
        UseTree::Name(name) if name.ident == "self" => {
            let Some(binding) = prefix.last().cloned() else {
                return Err(format!("{chunk}: `use self;` names no module"));
            };
            leaves.push(Leaf {
                path: prefix.clone(),
                binding,
                is_self: true,
            });
        }
        UseTree::Name(name) => {
            let mut path = prefix.clone();
            path.push(name.ident.to_string());
            leaves.push(Leaf {
                path,
                binding: name.ident.to_string(),
                is_self: false,
            });
        }
        UseTree::Rename(rename) => {
            let mut path = prefix.clone();
            path.push(rename.ident.to_string());
            leaves.push(Leaf {
                path,
                binding: rename.rename.to_string(),
                is_self: false,
            });
        }
        UseTree::Glob(_) => {
            return Err(format!(
                "{chunk}: a glob import (`{}::*`) binds names the tutorial cannot \
                 deduplicate; name them",
                prefix.join("::")
            ));
        }
        UseTree::Group(group) => {
            for tree in &group.items {
                collect_leaves(tree, prefix, leaves, chunk)?;
            }
        }
    }
    Ok(())
}

/// Print `leaves` as `use` items, one per parent module, in first-seen order.
fn print_imports(leaves: &[&Leaf]) -> String {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for leaf in leaves {
        let (parent, name) = if leaf.is_self {
            (leaf.path.join("::"), "self".to_owned())
        } else {
            let (name, parent) = leaf.path.split_last().expect("an import names an item");
            let last = leaf.path.last().expect("an import names an item");
            let name = if *last == leaf.binding {
                name.clone()
            } else {
                format!("{name} as {}", leaf.binding)
            };
            (parent.join("::"), name)
        };
        match groups.iter_mut().find(|(known, _)| *known == parent) {
            Some((_, names)) => names.push(name),
            None => groups.push((parent, vec![name])),
        }
    }
    groups
        .iter()
        .map(|(parent, names)| match names.as_slice() {
            [only] if only == "self" => format!("use {parent};"),
            [only] => format!("use {parent}::{only};"),
            names => format!("use {parent}::{{{}}};", names.join(", ")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The name a top-level item defines, if it defines one.
fn defined_name(item: &Item) -> Option<String> {
    let ident = match item {
        Item::Const(item) => &item.ident,
        Item::Enum(item) => &item.ident,
        Item::Fn(item) => &item.sig.ident,
        Item::Static(item) => &item.ident,
        Item::Struct(item) => &item.ident,
        Item::Trait(item) => &item.ident,
        Item::Type(item) => &item.ident,
        Item::Union(item) => &item.ident,
        _ => return None,
    };
    Some(ident.to_string())
}

/// Every `#[rustfmt::skip]` among `items` other than imports, at any depth:
/// on an item, a field, or a method, or inside a body.
///
/// Flattening deletes an import's `#[rustfmt::skip]` with the import's own
/// edits, since deleting a whole import deletes its attributes too, and two
/// edits must never overlap.
fn rustfmt_skips<'ast>(items: &[&'ast Item]) -> Vec<&'ast Attribute> {
    struct Finder<'ast> {
        found: Vec<&'ast Attribute>,
    }
    impl<'ast> Visit<'ast> for Finder<'ast> {
        fn visit_attribute(&mut self, attribute: &'ast Attribute) {
            if is_rustfmt_skip(attribute) {
                self.found.push(attribute);
            }
        }
    }
    let mut finder = Finder { found: Vec::new() };
    for item in items.iter().filter(|item| !matches!(item, Item::Use(_))) {
        finder.visit_item(item);
    }
    finder.found
}

/// Whether `attribute` is `#[rustfmt::skip]`, which only tells rustfmt how to
/// treat the example's source.
fn is_rustfmt_skip(attribute: &Attribute) -> bool {
    matches!(&attribute.meta, Meta::Path(path)
        if path.leading_colon.is_none()
            && path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .eq(["rustfmt", "skip"]))
}

/// The attribute marking `function` as a test, if any: one whose path ends in
/// `test`, as `#[test]` and `#[tokio::test]` do.
fn test_attribute(function: &ItemFn) -> Option<&Attribute> {
    function.attrs.iter().find(|attribute| {
        attribute
            .path()
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "test")
    })
}

/// Whether `attribute` is exactly `#[cfg(test)]` (or its inner form).
fn is_cfg_test(attribute: &Attribute) -> bool {
    matches!(&attribute.meta, Meta::List(list)
        if list.path.is_ident("cfg") && list.tokens.to_string() == "test")
}

/// The rejection of a `#[cfg(test)]` anywhere but on a module declaration.
fn cfg_test_outside_a_declaration(chunk: &Chunk) -> String {
    format!(
        "{}: `#[cfg(test)]` may mark only a module declaration; flattening would \
         have to delete it anywhere else, putting test code into the reader's \
         non-test build",
        chunk.file
    )
}

/// Reject a `#[cfg(test)]` at any depth of `item`.
fn reject_cfg_test(chunk: &Chunk, item: &Item) -> Result<(), String> {
    struct Finder {
        found: bool,
    }
    impl<'ast> Visit<'ast> for Finder {
        fn visit_attribute(&mut self, attribute: &'ast Attribute) {
            self.found |= is_cfg_test(attribute);
        }
    }
    let mut finder = Finder { found: false };
    finder.visit_item(item);
    if finder.found {
        return Err(cfg_test_outside_a_declaration(chunk));
    }
    Ok(())
}

/// Reject a doc comment at any depth of `item` but on the item itself: its
/// prose would have to interrupt the item's code.
fn reject_nested_docs(chunk: &Chunk, item: &Item) -> Result<(), String> {
    struct Finder<'ast> {
        own: &'ast [Attribute],
        found: bool,
    }
    impl<'ast> Visit<'ast> for Finder<'ast> {
        fn visit_attribute(&mut self, attribute: &'ast Attribute) {
            self.found |= is_doc(attribute) && !self.own.iter().any(|own| ptr::eq(own, attribute));
        }
    }
    let mut finder = Finder {
        own: item_attributes(item),
        found: false,
    };
    finder.visit_item(item);
    if finder.found {
        return Err(format!(
            "{}: a doc comment stands only on a top-level item, and its prose renders \
             before the whole item; move it to the enclosing item",
            chunk.file
        ));
    }
    Ok(())
}

/// Every visibility marker on `item`, its fields, and its associated items.
fn visibilities(item: &Item) -> impl Iterator<Item = &Visibility> {
    let mut found: Vec<&Visibility> = Vec::new();
    match item {
        Item::Const(item) => found.push(&item.vis),
        Item::Enum(item) => found.push(&item.vis),
        Item::Fn(item) => found.push(&item.vis),
        Item::Static(item) => found.push(&item.vis),
        Item::Struct(item) => {
            found.push(&item.vis);
            found.extend(item.fields.iter().map(|field| &field.vis));
        }
        Item::Trait(item) => found.push(&item.vis),
        Item::Type(item) => found.push(&item.vis),
        Item::Union(item) => {
            found.push(&item.vis);
            found.extend(item.fields.named.iter().map(|field| &field.vis));
        }
        Item::Impl(item) => {
            for associated in &item.items {
                match associated {
                    ImplItem::Const(associated) => found.push(&associated.vis),
                    ImplItem::Fn(associated) => found.push(&associated.vis),
                    ImplItem::Type(associated) => found.push(&associated.vis),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    found
        .into_iter()
        .filter(|vis| !matches!(vis, Visibility::Inherited))
}

impl Program {
    /// Reject a path through `crate`, `super`, `self`, or a module of the
    /// example anywhere in `item`, macro arguments included: flattening
    /// deletes the imports such paths rely on, so it cannot keep them
    /// meaningful.
    fn reject_crate_paths(&self, chunk: &Chunk, item: &Item) -> Result<(), String> {
        struct Finder<'a> {
            modules: Vec<&'a String>,
            found: Option<String>,
        }
        impl<'ast> Visit<'ast> for Finder<'_> {
            fn visit_path(&mut self, path: &'ast syn::Path) {
                if self.found.is_none()
                    && path.segments.len() > 1
                    && is_relative_start(&path.segments[0].ident.to_string(), &self.modules)
                {
                    self.found = Some(path.to_token_stream().to_string());
                }
                visit::visit_path(self, path);
            }
            fn visit_macro(&mut self, mac: &'ast syn::Macro) {
                if self.found.is_none() {
                    self.found = crate_path_in_tokens(mac.tokens.clone(), &self.modules);
                }
                visit::visit_macro(self, mac);
            }
        }
        let mut finder = Finder {
            modules: self.modules.iter().collect(),
            found: None,
        };
        finder.visit_item(item);
        match finder.found {
            Some(path) => Err(format!(
                "{}: `{}` is a path inside the crate outside an import; import the \
                 item instead",
                chunk.file,
                normalize_tree(&path)
            )),
            None => Ok(()),
        }
    }
}

/// The first path inside the crate in `tokens` (an identifier that starts one,
/// followed by `::`), searching groups.
fn crate_path_in_tokens(tokens: TokenStream, modules: &[&String]) -> Option<String> {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    for (index, token) in tokens.iter().enumerate() {
        match token {
            TokenTree::Ident(ident) if is_relative_start(&ident.to_string(), modules) => {
                if let Some(TokenTree::Punct(colon)) = tokens.get(index + 1)
                    && colon.as_char() == ':'
                {
                    return Some(format!("{ident}::…"));
                }
            }
            TokenTree::Group(group) => {
                if let Some(found) = crate_path_in_tokens(group.stream(), modules) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

/// Byte offsets for the positions spans report.
struct Lines<'a> {
    /// The text the positions index.
    source: &'a str,
    /// The byte offset at which each line starts.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    /// Index the lines of `source`.
    fn new(source: &'a str) -> Self {
        let starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { source, starts }
    }

    /// The byte offset of a span position (a 1-based line and a 0-based
    /// column counted in characters).
    fn offset(&self, at: LineColumn) -> usize {
        let start = self.starts[at.line - 1];
        self.source[start..]
            .char_indices()
            .nth(at.column)
            .map_or(self.source.len(), |(index, _)| start + index)
    }

    /// The byte range `tokens` spans.
    fn range(&self, tokens: TokenStream) -> Range<usize> {
        let mut tokens = tokens.into_iter();
        let first = tokens.next().expect("a syntax node has tokens").span();
        let last = tokens.last().map_or(first, |token| token.span());
        self.offset(first.start())..self.offset(last.end())
    }

    /// Where a chunk boundary in front of the token at `offset` falls.
    ///
    /// It falls at the start of the token's line when only whitespace
    /// precedes the token there, so the boundary carries the line's
    /// indentation along with it, and at the token itself otherwise.
    fn boundary(&self, offset: usize) -> usize {
        let line_start = self.source[..offset]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        if self.source[line_start..offset].trim().is_empty() {
            line_start
        } else {
            offset
        }
    }

    /// An edit replacing `tokens` with `replacement`, widened over whole lines
    /// when the tokens fill them, so a deletion leaves no blank line behind.
    fn whole_lines(&self, tokens: TokenStream, replacement: String) -> Edit {
        let Range { mut start, mut end } = self.range(tokens);
        let line_start = self.source[..start]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let line_end = self.source[end..]
            .find('\n')
            .map_or(self.source.len(), |index| end + index + 1);
        if self.source[line_start..start].trim().is_empty()
            && self.source[end..line_end].trim().is_empty()
        {
            let indentation = &self.source[line_start..start];
            start = line_start;
            end = line_end;
            if !replacement.is_empty() {
                return Edit {
                    range: start..end,
                    replacement: format!("{indentation}{replacement}\n"),
                };
            }
        }
        Edit {
            range: start..end,
            replacement,
        }
    }

    /// An edit deleting the blank lines between `above` and `below`, if
    /// nothing but blank lines separates them.
    ///
    /// The edit starts after the line `above` ends on and stops at the line
    /// `below` starts on, so it touches but never overlaps the whole-line edit
    /// of either item.
    fn blank_lines_between(&self, above: &impl ToTokens, below: &impl ToTokens) -> Option<Edit> {
        let end = self.range(above.to_token_stream()).end;
        let start = self.range(below.to_token_stream()).start;
        let gap_start = end + self.source[end..start].find('\n')? + 1;
        let gap_end = self.source[..start].rfind('\n')? + 1;
        (gap_start < gap_end && self.source[gap_start..gap_end].trim().is_empty()).then(|| Edit {
            range: gap_start..gap_end,
            replacement: String::new(),
        })
    }

    /// An edit deleting an attribute: its whole lines when it stands on lines
    /// of its own, and otherwise the attribute and the spaces after it.
    fn attribute(&self, attribute: &Attribute) -> Edit {
        let Range { start, end } = self
            .whole_lines(attribute.to_token_stream(), String::new())
            .range;
        let trailing = if self.source[..end].ends_with('\n') {
            0
        } else {
            self.source[end..].len() - self.source[end..].trim_start_matches(' ').len()
        };
        Edit {
            range: start..end + trailing,
            replacement: String::new(),
        }
    }

    /// An edit deleting a visibility marker and the spaces after it.
    fn visibility(&self, vis: &Visibility) -> Edit {
        let Range { start, end } = match vis {
            Visibility::Public(token) => self.span(token.span),
            Visibility::Restricted(restricted) => {
                self.span(restricted.pub_token.span).start
                    ..self.span(restricted.paren_token.span.close()).end
            }
            Visibility::Inherited => unreachable!("only written visibilities are deleted"),
        };
        let trailing = self.source[end..].len() - self.source[end..].trim_start_matches(' ').len();
        Edit {
            range: start..end + trailing,
            replacement: String::new(),
        }
    }

    /// The byte range of one token's span.
    fn span(&self, span: Span) -> Range<usize> {
        self.offset(span.start())..self.offset(span.end())
    }
}

/// One replacement of a byte range of a chunk's source.
struct Edit {
    /// The bytes replaced.
    range: Range<usize>,
    /// The text that takes their place.
    replacement: String,
}

/// Apply `edits`, which must not overlap and must fall inside `range`, to
/// the `range` of `source`.
fn apply<'e>(
    source: &str,
    range: &Range<usize>,
    edits: impl IntoIterator<Item = &'e Edit>,
) -> String {
    let mut edits: Vec<&Edit> = edits.into_iter().collect();
    edits.sort_by_key(|edit| edit.range.start);
    let mut out = String::with_capacity(range.len());
    let mut at = range.start;
    for edit in edits {
        out.push_str(&source[at..edit.range.start]);
        out.push_str(&edit.replacement);
        at = edit.range.end;
    }
    out.push_str(&source[at..range.end]);
    out
}

/// Collapse runs of blank lines to one, and trim blank lines at either end.
fn tidy(text: &str) -> String {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() && out.last().is_none_or(|last: &&str| last.trim().is_empty()) {
            continue;
        }
        out.push(line);
    }
    while out.last().is_some_and(|last| last.trim().is_empty()) {
        out.pop();
    }
    out.join("\n")
}

/// Render the fragment for chunk `index`: a `no_run` doctest showing that
/// chunk, with every earlier chunk as hidden lines before it and, for a test
/// chunk, its test copy as hidden lines after it.
///
/// Every fragment but the last allows dead code and unused imports, since a
/// prefix defines and imports items only later chunks use, and ends with a
/// hidden `main` so that its items stay top-level. The last fragment, the whole
/// program, allows neither, so an item or import that nothing uses fails it.
pub fn fragment(flattened: &[Flattened], index: usize) -> Result<String, String> {
    let last = index + 1 == flattened.len();
    let mut out = String::from("\n```no_run\n");
    if !last {
        out.push_str("# #![allow(dead_code, unused_imports)]\n");
    }
    for earlier in &flattened[..index] {
        for line in earlier.text.lines().chain(std::iter::once("")) {
            out.push_str(&hidden(line));
        }
    }
    for line in flattened[index].text.lines() {
        let trimmed = line.trim_start();
        if trimmed == "#" || trimmed.starts_with("# ") || trimmed.starts_with("##") {
            return Err(format!(
                "a line of the chunk at position {index} would be hidden or unescaped \
                 by rustdoc: {line}"
            ));
        }
        out.push_str(line);
        out.push('\n');
    }
    if let Some(copy) = &flattened[index].test_copy {
        for line in std::iter::once("").chain(copy.lines()) {
            out.push_str(&hidden(line));
        }
    }
    if !last {
        out.push_str("# fn main() {}\n");
    }
    out.push_str("```\n");
    Ok(out)
}

/// One hidden doctest line.
fn hidden(line: &str) -> String {
    if line.is_empty() {
        "#\n".to_owned()
    } else {
        format!("# {line}\n")
    }
}

/// Render the tutorial: each prose part, and each chunk's fragment, given
/// `flattened`, the flattening of every chunk the parts refer to.
///
/// Each cut in the prose ends one piece of the rendered tutorial and starts
/// the next, so the result holds one more piece than the prose holds cuts.
///
/// A chunk that flattening leaves empty renders nothing, and its fragment is
/// left out of every later fragment's hidden lines, so the last chunk with
/// text is the one whose fragment shows the program complete.
pub fn render(parts: &[Part], flattened: &[Flattened]) -> Result<Vec<String>, String> {
    let shown: Vec<Flattened> = flattened
        .iter()
        .filter(|chunk| !chunk.text.is_empty())
        .cloned()
        .collect();
    let mut pieces = vec![String::new()];
    let mut next = 0;
    for part in parts {
        match part {
            Part::Prose(text) => {
                let mut between_cuts = split_at_cuts(text)?.into_iter();
                let first = between_cuts.next().unwrap_or_default();
                let current = pieces.last_mut().expect("`pieces` starts with one piece");
                current.push('\n');
                current.push_str(first);
                for after in between_cuts {
                    pieces.push(after.to_owned());
                }
                let current = pieces.last_mut().expect("`pieces` starts with one piece");
                current.push('\n');
            }
            Part::Code(index) => {
                let chunk = flattened
                    .get(*index)
                    .ok_or_else(|| format!("no flattened chunk at position {index}"))?;
                if !chunk.text.is_empty() {
                    let current = pieces.last_mut().expect("`pieces` starts with one piece");
                    current.push_str(&fragment(&shown, next)?);
                    next += 1;
                }
            }
        }
    }
    Ok(pieces)
}

/// The text that opens an HTML comment, and so every cut.
const CUT_OPEN: &str = "<!--";

/// The text that closes an HTML comment, and so every cut.
const CUT_CLOSE: &str = "-->";

/// `text` divided at each of its cuts, without the cuts: one more stretch
/// than the text holds HTML comments. A comment without its closing `-->` is
/// rejected.
pub fn split_at_cuts(text: &str) -> Result<Vec<&str>, String> {
    let mut stretches = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(CUT_OPEN) {
        let after = &rest[at + CUT_OPEN.len()..];
        let close = after.find(CUT_CLOSE).ok_or_else(|| {
            format!("the tutorial's prose opens an HTML comment it never closes with `{CUT_CLOSE}`")
        })?;
        stretches.push(&rest[..at]);
        rest = &after[close + CUT_CLOSE.len()..];
    }
    stretches.push(rest);
    Ok(stretches)
}

/// The directory below `$OUT_DIR` holding the rendered tutorial's pieces.
pub const PIECES: &str = "tutorial";

/// The path below `$OUT_DIR` of the rendered tutorial's piece at `index`.
pub fn piece_path(index: usize) -> String {
    format!("{PIECES}/{index}.md")
}

/// Check that `tutorial`, the source of `src/tutorial.rs`, includes each of
/// the rendered tutorial's `pieces` exactly once, in order, explaining the
/// first difference otherwise.
///
/// An include is an inner `#![doc = include_str!(...)]` attribute whose
/// arguments hold a string literal naming a piece's path, `"/tutorial/0.md"`
/// for the first.
pub fn check_includes(tutorial: &str, pieces: usize) -> Result<(), String> {
    let file = parse(tutorial, "src/tutorial.rs")?;
    let mut included = Vec::new();
    for attribute in &file.attrs {
        if let Meta::NameValue(pair) = &attribute.meta
            && pair.path.is_ident("doc")
            && let Expr::Macro(call) = &pair.value
            && call.mac.path.is_ident("include_str")
        {
            included.extend(
                string_literals(call.mac.tokens.clone())
                    .iter()
                    .find_map(|path| {
                        path.strip_prefix(&format!("/{PIECES}/"))?
                            .strip_suffix(".md")?
                            .parse::<usize>()
                            .ok()
                    }),
            );
        }
    }
    let expected: Vec<usize> = (0..pieces).collect();
    if included == expected {
        return Ok(());
    }
    Err(format!(
        "src/tutorial.rs must include the rendered tutorial's pieces 0 through {}, \
         each once and in order, as `#![doc = include_str!(concat!(env!(\"OUT_DIR\"), \
         \"/{PIECES}/0.md\"))]` and so on; it includes {included:?}",
        pieces.saturating_sub(1)
    ))
}

/// The values of the string literals in `tokens`, searching groups.
fn string_literals(tokens: TokenStream) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![tokens];
    while let Some(tokens) = pending.pop() {
        for token in tokens {
            match token {
                TokenTree::Literal(literal) => {
                    if let Lit::Str(string) = Lit::new(literal) {
                        found.push(string.value());
                    }
                }
                TokenTree::Group(group) => pending.push(group.stream()),
                _ => {}
            }
        }
    }
    found
}
