//! What a source file defines, in the order it is written.

use std::ops::RangeInclusive;

use tree_sitter::{Node, Parser, Tree};

use crate::lang::Lang;

/// The most characters of [`Definition::signature`].
const SIGNATURE_LIMIT: usize = 160;
/// How much code is looked at for it: a definition may hold the rest of the file.
const SIGNATURE_SOURCE: usize = 8 * SIGNATURE_LIMIT;

/// What a reader of the file would look for: no variable inside a function, and
/// nothing whose name is a pattern such as `{ a, b }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// Of an `impl` block, its type.
    pub name: String,
    /// The names of what it stands in directly: an `impl` block has its type and
    /// then its trait.
    pub parents: Vec<String>,
    /// In how many other definitions it stands.
    pub depth: usize,
    /// One word, such as `fn` or `struct`.
    pub kind: &'static str,
    /// From 1.
    pub lines: RangeInclusive<usize>,
    /// The code before the body on one line, for a reader.
    pub signature: String,
    pub is_test: bool,
}

/// What was taken from the definitions of a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definitions<T> {
    pub items: Vec<T>,
    /// Part of the source does not parse: something may be missing from `items`,
    /// and lines may be wrong.
    pub has_errors: bool,
}

/// What counts as a definition in one language, by the node kinds of its grammar.
struct Rules {
    /// The kinds, each with its word for [`Definition::kind`].
    items: &'static [(&'static str, &'static str)],
    /// Kinds whose body is no part of the shape: it can change without changing
    /// what is declared. Of the others, everything is.
    without_body: &'static [&'static str],
    scopes: &'static [&'static str],
    functions: &'static [&'static str],
}

const RUST: Rules = Rules {
    items: &[
        ("function_item", "fn"),
        ("function_signature_item", "fn"),
        ("struct_item", "struct"),
        ("enum_item", "enum"),
        ("union_item", "union"),
        ("trait_item", "trait"),
        ("mod_item", "mod"),
        ("const_item", "const"),
        ("static_item", "static"),
        ("type_item", "type"),
        ("macro_definition", "macro"),
        ("impl_item", "impl"),
    ],
    without_body: &["function_item", "mod_item", "impl_item"],
    scopes: &["mod_item", "trait_item", "impl_item"],
    functions: &["function_item"],
};

/// JavaScript too, whose grammar has the same names for what both have.
const TYPESCRIPT: Rules = Rules {
    items: &[
        ("function_declaration", "function"),
        ("generator_function_declaration", "function"),
        ("function_signature", "function"),
        ("class_declaration", "class"),
        ("abstract_class_declaration", "class"),
        ("interface_declaration", "interface"),
        ("type_alias_declaration", "type"),
        ("enum_declaration", "enum"),
        ("method_definition", "method"),
        ("method_signature", "method"),
        ("abstract_method_signature", "method"),
        ("variable_declarator", VARIABLE),
        ("public_field_definition", "field"),
        ("internal_module", "namespace"),
        ("module", "namespace"),
    ],
    without_body: &[
        "function_declaration",
        "generator_function_declaration",
        "method_definition",
        "class_declaration",
        "abstract_class_declaration",
        "internal_module",
        "module",
        // Only a function in them has a body.
        "variable_declarator",
        "public_field_definition",
    ],
    scopes: &[
        "class_declaration",
        "abstract_class_declaration",
        "interface_declaration",
        "internal_module",
        "module",
    ],
    functions: &[
        "function_declaration",
        "generator_function_declaration",
        "method_definition",
        "arrow_function",
        "function_expression",
        "generator_function",
    ],
};

const PYTHON: Rules = Rules {
    items: &[
        ("function_definition", "def"),
        ("class_definition", "class"),
    ],
    without_body: &["function_definition", "class_definition"],
    scopes: &["class_definition"],
    functions: &["function_definition"],
};

const GO: Rules = Rules {
    items: &[
        ("function_declaration", "func"),
        ("method_declaration", "func"),
        ("type_spec", "type"),
    ],
    without_body: &["function_declaration", "method_declaration"],
    scopes: &[],
    functions: &["function_declaration", "method_declaration"],
};

const BASH: Rules = Rules {
    items: &[("function_definition", "function")],
    without_body: &["function_definition"],
    scopes: &[],
    functions: &["function_definition"],
};

const VARIABLE: &str = "variable";

fn rules(lang: Lang) -> Option<&'static Rules> {
    Some(match lang {
        Lang::Rust => &RUST,
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => &TYPESCRIPT,
        Lang::Python => &PYTHON,
        Lang::Go => &GO,
        Lang::Bash => &BASH,
        Lang::Toml | Lang::Json => return None,
    })
}

impl Lang {
    /// Whether [`definitions`] knows what this language defines.
    pub fn has_definitions(self) -> bool {
        rules(self).is_some()
    }
}

/// Everything that `source` defines. `None` for a language without definitions,
/// or when there is no syntax tree at all.
pub fn definitions(source: &str, lang: Lang) -> Option<Definitions<Definition>> {
    collect(source, lang, |found| found.definition(source, lang))
}

/// The shapes of the definitions, also of variables inside functions, that `wanted`
/// picks by their names and by the names of all they stand in, from the outside to
/// the inside. An `impl` block answers to its type and to its trait.
///
/// A shape is the tokens that make up what is declared, without the words of
/// comments. The hash of a saved handoff claim comes from it, so it must never change
/// for the same Rust or TypeScript source.
pub fn shapes(
    source: &str,
    lang: Lang,
    wanted: impl Fn(&[&str], &[Vec<&str>]) -> bool,
) -> Option<Definitions<String>> {
    collect(source, lang, |found| {
        wanted(found.names, found.scope).then(|| shape(source, lang, found.node))
    })
}

fn parse(source: &str, lang: Lang) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&lang.ts_language()).ok()?;
    parser.parse(source, None)
}

/// One definition during the walk through the syntax tree. It borrows its names,
/// because a definition may hold the rest of the file, and so may the next in it.
struct Found<'a> {
    node: Node<'a>,
    names: &'a [&'a str],
    /// The names of what it stands in, from the outside to the inside.
    scope: &'a [Vec<&'a str>],
    /// One word, such as `fn` or `struct`.
    kind: &'static str,
    has_test_attribute: bool,
    /// A variable inside a function.
    is_local: bool,
}

impl Found<'_> {
    fn definition(&self, source: &str, lang: Lang) -> Option<Definition> {
        let name = self.names[0];
        if self.is_local || !is_plain(name) {
            return None;
        }
        let parents = self.scope.last().into_iter().flatten();
        Some(Definition {
            name: name.to_string(),
            parents: parents
                .filter(|name| is_plain(name))
                .map(|name| name.to_string())
                .collect(),
            depth: self.scope.len(),
            kind: self.kind,
            lines: lines(self.node),
            signature: signature(source, self.node),
            is_test: self.has_test_attribute || is_named_like_a_test(lang, self.kind, name),
        })
    }
}

/// `take` of each definition in `source`, in the order it is written. Code may nest
/// as deep as the file is long, so this keeps its place on the heap: a call for each
/// level would overflow the stack, which ends the whole process.
fn collect<T>(
    source: &str,
    lang: Lang,
    take: impl Fn(&Found) -> Option<T>,
) -> Option<Definitions<T>> {
    let rules = rules(lang)?;
    let tree = parse(source, lang)?;
    let mut result = Definitions {
        items: Vec::new(),
        has_errors: tree.root_node().has_error(),
    };
    let mut scope = Vec::new();
    // How many functions the current node stands in.
    let mut functions = 0;
    // For each node above the current one, whether it is a scope and a function.
    let mut above = Vec::new();
    // An attribute before the current node says that it is a test.
    let mut test = false;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        match node.kind() {
            "attribute_item" => test |= is_test_attribute(text(source, node)),
            "line_comment" | "block_comment" => {}
            kind => {
                let has_test_attribute = std::mem::take(&mut test);
                let item = rules.items.iter().find(|(name, _)| *name == kind);
                let names = item.map(|_| names(source, node)).unwrap_or_default();
                let is_scope = rules.scopes.contains(&kind) && !names.is_empty();
                if let Some((_, kind)) = item.filter(|_| !names.is_empty()) {
                    let found = Found {
                        node,
                        names: &names,
                        scope: &scope,
                        kind,
                        has_test_attribute,
                        is_local: *kind == VARIABLE && functions > 0,
                    };
                    result.items.extend(take(&found));
                }
                if cursor.goto_first_child() {
                    let is_function = rules.functions.contains(&kind);
                    if is_scope {
                        scope.push(names);
                    }
                    functions += usize::from(is_function);
                    above.push((is_scope, is_function));
                    continue;
                }
            }
        }
        while !cursor.goto_next_sibling() {
            test = false;
            let Some((is_scope, is_function)) = above.pop() else {
                return Some(result);
            };
            cursor.goto_parent();
            if is_scope {
                scope.pop();
            }
            functions -= usize::from(is_function);
        }
    }
}

fn text<'s>(source: &'s str, node: Node) -> &'s str {
    &source[node.byte_range()]
}

fn names<'s>(source: &'s str, node: Node) -> Vec<&'s str> {
    let field = |name| Some(text(source, node.child_by_field_name(name)?));
    if node.kind() == "impl_item" {
        let names = ["type", "trait"].into_iter().filter_map(field);
        return names.map(base_type_name).collect();
    }
    field("name").into_iter().collect()
}

/// Whether a name is no pattern such as `{ a, b }`.
fn is_plain(name: &str) -> bool {
    let is_plain = |c: char| !matches!(c, '{' | '[' | '"' | '\'') && !c.is_whitespace();
    name.chars().all(is_plain)
}

/// `#[test]`, `#[tokio::test]` and the like, but not `#[cfg(test)]`.
fn is_test_attribute(attribute: &str) -> bool {
    let path = attribute.trim_start_matches(['#', '[', ' ']);
    let end = path.find(['(', ']', '=', ' ']).unwrap_or(path.len());
    path[..end].ends_with("test")
}

fn is_named_like_a_test(lang: Lang, kind: &str, name: &str) -> bool {
    match lang {
        Lang::Python => kind == "def" && name.starts_with("test"),
        Lang::Go => kind == "func" && name.starts_with("Test"),
        _ => false,
    }
}

fn signature(source: &str, node: Node) -> String {
    let end = body_start(node).unwrap_or(node.end_byte());
    let code = source[node.start_byte()..end].chars();
    let code: String = code.take(SIGNATURE_SOURCE).collect();
    let mut line = String::new();
    let mut left = SIGNATURE_LIMIT;
    for word in code.split_whitespace() {
        let space = usize::from(!line.is_empty());
        let length = word.chars().count() + space;
        if length > left {
            line.push('…');
            break;
        }
        left -= length;
        line.push_str(&" "[..space]);
        line.push_str(word);
    }
    line
}

/// Tokens joined by single spaces rather than the text, so that rustfmt cannot
/// change it, while the contents of a string stay exact.
fn shape(source: &str, lang: Lang, node: Node) -> String {
    let bodyless = rules(lang).is_some_and(|rules| rules.without_body.contains(&node.kind()));
    let body = body_start(node).filter(|_| bodyless);
    let end = body.unwrap_or(node.end_byte());
    let mut tokens = Vec::new();
    let mut cursor = node.walk();
    while cursor.node().start_byte() < end {
        if cursor.goto_first_child() {
            continue;
        }
        let token = cursor.node();
        if !matches!(token.kind(), "line_comment" | "block_comment" | "comment") {
            tokens.push(text(source, token));
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return tokens.join(" ");
            }
        }
    }
    tokens.join(" ")
}

/// Where the body begins, also that of a function in a variable or a field.
fn body_start(node: Node) -> Option<usize> {
    let body = node.child_by_field_name("body").or_else(|| {
        let value = node.child_by_field_name("value")?;
        [
            "arrow_function",
            "function_expression",
            "generator_function",
        ]
        .contains(&value.kind())
        .then(|| value.child_by_field_name("body"))?
    });
    body.map(|body| body.start_byte())
}

fn lines(node: Node) -> RangeInclusive<usize> {
    let (start, end) = (node.start_position(), node.end_position());
    // A node that ends with a line break ends at the start of the next line.
    let last = end.row + usize::from(end.column > 0);
    start.row + 1..=last.max(start.row + 1)
}

/// `Resolver` from `Resolver<'a, T>` and from `crate::seams::Resolver`.
fn base_type_name(text: &str) -> &str {
    let head = text.split('<').next().unwrap_or(text).trim();
    head.rsplit("::").next().unwrap_or(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kind, parents, name and lines of each definition.
    fn found(source: &str, lang: Lang) -> Vec<String> {
        let found = definitions(source, lang).unwrap();
        assert!(!found.has_errors);
        let line = |item: &Definition| {
            let mut name = item.parents.join("+");
            if item.depth > 0 {
                name.push('/');
            }
            name.push_str(&item.name);
            let mark = if item.is_test { " test" } else { "" };
            format!("{} {name} {:?}{mark}", item.kind, item.lines)
        };
        found.items.iter().map(line).collect()
    }

    #[test]
    fn rust_items_have_their_scope_lines_and_tests() {
        let source = "\
/// Doc.
pub struct Gate<T> { level: T }
impl<T> Check for crate::Gate<T> {
    fn pass(&self) -> bool {
        const LOCAL: u8 = 1;
        true
    }
}
#[cfg(test)]
mod tests {
    #[tokio::test(flavor = \"current_thread\")]
    // Why.
    #[should_panic]
    async fn passes() {}
    #[cfg(test)]
    fn helper() {}
}
";
        assert_eq!(
            found(source, Lang::Rust),
            [
                "struct Gate 2..=2",
                "impl Gate 3..=8",
                "fn Gate+Check/pass 4..=7",
                "const Gate+Check/LOCAL 5..=5",
                "mod tests 10..=17",
                "fn tests/passes 14..=14 test",
                "fn tests/helper 16..=16",
            ]
        );
    }

    #[test]
    fn the_other_languages_are_read_too() {
        let source = "\
export class Gate {
  private open = (a: string) => { const inner = 1; return inner; };
  pass(): boolean { return true; }
}
export const LIMIT = 4;
";
        let expected = [
            "class Gate 1..=4",
            "field Gate/open 2..=2",
            "method Gate/pass 3..=3",
            "variable LIMIT 5..=5",
        ];
        assert_eq!(found(source, Lang::TypeScript), expected);
        let source = "function go() { let a = 1; }\nconst f = async () => 1;\n";
        assert_eq!(
            found(source, Lang::JavaScript),
            ["function go 1..=1", "variable f 2..=2"]
        );
        let source = "class Gate:\n    @cached\n    def level(self):\n        return 1\n\ndef test_it():\n    pass\n";
        assert_eq!(
            found(source, Lang::Python),
            [
                "class Gate 1..=4",
                "def Gate/level 3..=4",
                "def test_it 6..=7 test"
            ]
        );
        let source = "package a\n\ntype Gate struct {\n\tLevel int\n}\n\nfunc (g *Gate) Pass() bool { return true }\nfunc TestPass(t *testing.T) {}\n";
        assert_eq!(
            found(source, Lang::Go),
            [
                "type Gate 3..=5",
                "func Pass 7..=7",
                "func TestPass 8..=8 test"
            ]
        );
        let source = "#!/bin/sh\ngo() {\n  echo hi\n}\n";
        assert_eq!(found(source, Lang::Bash), ["function go 2..=4"]);
        for lang in [Lang::Toml, Lang::Json] {
            assert!(!lang.has_definitions() && definitions("", lang).is_none());
        }
    }

    #[test]
    fn a_signature_is_one_line_before_the_body() {
        let signature = |source, lang| {
            let found = definitions(source, lang).unwrap();
            found.items[0].signature.clone()
        };
        let source =
            "pub fn pass(\n    a: u8, // why\n) -> bool\nwhere\n    u8: Copy,\n{\n    true\n}";
        assert_eq!(
            signature(source, Lang::Rust),
            "pub fn pass( a: u8, // why ) -> bool where u8: Copy,"
        );
        let source = "const open = (a: string): void => { go(a); };";
        assert_eq!(
            signature(source, Lang::TypeScript),
            "open = (a: string): void =>"
        );
        let long = format!("const LONG: [u8; 900] = [{}];", "1, ".repeat(900));
        let cut = signature(&long, Lang::Rust);
        assert!(cut.starts_with("const LONG: [u8; 900] = [1, 1") && cut.ends_with('…'));
        assert!(cut.chars().count() <= SIGNATURE_LIMIT + 1);
    }

    #[test]
    fn a_broken_file_says_so_and_keeps_the_rest() {
        let found = definitions("fn whole() {}\nfn broken( {\n", Lang::Rust).unwrap();
        assert!(found.has_errors);
        assert_eq!(found.items[0].name, "whole");
    }

    #[test]
    fn a_shape_is_picked_by_its_names_and_by_all_that_it_stands_in() {
        let source = "\
mod a { impl Check for Gate { fn pass(&self) -> bool { true } } }
fn pass(level: /* why */ u8) {}
";
        let found = shapes(source, Lang::Rust, |names, _| names == ["pass"]);
        assert_eq!(
            found.unwrap().items,
            ["fn pass ( & self ) -> bool", "fn pass ( level : /* */ u8 )"]
        );
        let found = shapes(source, Lang::Rust, |_, scope| {
            *scope == [vec!["a"], vec!["Gate", "Check"]]
        });
        assert_eq!(found.unwrap().items, ["fn pass ( & self ) -> bool"]);
        let source = "function go() { const { a, b } = f('x  y'); }";
        let found = shapes(source, Lang::JavaScript, |names, _| names == ["{ a, b }"]);
        assert_eq!(found.unwrap().items, ["{ a , b } = f ( ' x  y ' )"]);
    }

    /// A stack that overflows ends the process, so this runs on one of the size that
    /// the daemon's blocking threads have.
    #[test]
    fn code_that_nests_as_deep_as_the_file_is_long_is_read() {
        const LEVELS: usize = 50_000;
        let nested = |open: &str, end: &str| open.repeat(LEVELS) + &end.repeat(LEVELS);
        let union: String = (0..LEVELS).map(|n| format!("  | 'icon-{n}'\n")).collect();
        let joined = " +\n'b'".repeat(LEVELS);
        let files = [
            (format!("type Whole =\n{union};\n"), Lang::TypeScript, 1),
            (format!("const Whole = 'a'{joined};\n"), Lang::JavaScript, 1),
            (
                format!("class Whole:\n    a = 'a'{}\n", " + 'b'".repeat(LEVELS)),
                Lang::Python,
                1,
            ),
            (
                format!("const Whole: [u8; 0] = {};\n", nested("[", "]")),
                Lang::Rust,
                1,
            ),
            // Each definition holds all the next ones.
            (nested("mod a{", "}"), Lang::Rust, LEVELS),
            (nested("const a=f(()=>{", "});"), Lang::JavaScript, 1),
        ];
        let read = move || {
            for (source, lang, count) in files {
                let found = definitions(&source, lang).unwrap();
                assert!(!found.has_errors);
                assert_eq!(found.items.len(), count);
                let whole = shapes(&source, lang, |names, _| names == ["Whole"]).unwrap();
                assert_eq!(whole.items.len(), usize::from(source.contains("Whole")));
            }
        };
        let thread = std::thread::Builder::new().stack_size(2 * 1024 * 1024);
        thread.spawn(read).unwrap().join().unwrap();
    }

    #[test]
    fn base_type_name_reduces_to_the_bare_identifier() {
        assert_eq!(
            base_type_name("FileExistsResolver<'a, T>"),
            "FileExistsResolver"
        );
        assert_eq!(
            base_type_name("crate::seams::FileExistsResolver"),
            "FileExistsResolver"
        );
        assert_eq!(base_type_name("Foo"), "Foo");
        assert_eq!(base_type_name(" a::B<C<D>> "), "B");
    }
}
