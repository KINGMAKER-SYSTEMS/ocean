//! What a source file defines, in the order it is written.

use std::ops::RangeInclusive;

use tree_sitter::Node;

use crate::lang::Lang;
use crate::summary::parse;

/// The most characters of [`Definition::signature`].
const SIGNATURE_LIMIT: usize = 160;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// The name. An `impl` block answers to its type and then to its trait.
    pub names: Vec<String>,
    /// The names of what it stands in, from the outside to the inside.
    pub scope: Vec<Vec<String>>,
    /// One word, such as `fn` or `struct`.
    pub kind: &'static str,
    /// From 1.
    pub lines: RangeInclusive<usize>,
    /// The code before the body on one line, for a reader.
    pub signature: String,
    /// The tokens that make up what is declared, without comments. The hash of a
    /// saved handoff claim comes from this text, so it must never change for the
    /// same Rust or TypeScript source.
    pub shape: String,
    pub is_test: bool,
    /// A variable inside a function.
    pub is_local: bool,
}

impl Definition {
    /// The name, if a reader of the file would look for it: not of a variable inside
    /// a function, and no pattern such as `{ a, b }`.
    pub fn plain_name(&self) -> Option<&str> {
        let name = self.names.first().filter(|_| !self.is_local)?;
        let is_plain = |c: char| !matches!(c, '{' | '[' | '"' | '\'') && !c.is_whitespace();
        name.chars().all(is_plain).then_some(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definitions {
    pub items: Vec<Definition>,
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
pub fn definitions(source: &str, lang: Lang) -> Option<Definitions> {
    let rules = rules(lang)?;
    let tree = parse(source, lang)?;
    let mut walk = Walk {
        source,
        lang,
        rules,
        scope: Vec::new(),
        functions: 0,
        items: Vec::new(),
    };
    walk.visit(tree.root_node(), false);
    Some(Definitions {
        items: walk.items,
        has_errors: tree.root_node().has_error(),
    })
}

struct Walk<'s> {
    source: &'s str,
    lang: Lang,
    rules: &'static Rules,
    scope: Vec<Vec<String>>,
    /// How many functions the current node stands in.
    functions: usize,
    items: Vec<Definition>,
}

impl Walk<'_> {
    /// `test`: an attribute before the node says that it is one.
    fn visit(&mut self, node: Node, test: bool) {
        let kind = node.kind();
        let item = self.rules.items.iter().find(|(name, _)| *name == kind);
        let names = item.map(|_| self.names(node)).unwrap_or_default();
        if let Some((_, word)) = item.filter(|_| !names.is_empty()) {
            let is_test = test || self.is_named_like_a_test(word, &names[0]);
            self.items.push(Definition {
                scope: self.scope.clone(),
                kind: word,
                lines: lines(node),
                signature: self.signature(node),
                shape: self.shape(node),
                is_test,
                is_local: *word == VARIABLE && self.functions > 0,
                names: names.clone(),
            });
        }
        let scope = self.rules.scopes.contains(&kind) && !names.is_empty();
        let function = self.rules.functions.contains(&kind);
        if scope {
            self.scope.push(names);
        }
        self.functions += usize::from(function);
        let mut test = false;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "attribute_item" => test |= self.is_test_attribute(child),
                "line_comment" | "block_comment" => {}
                _ => self.visit(child, std::mem::take(&mut test)),
            }
        }
        self.functions -= usize::from(function);
        if scope {
            self.scope.pop();
        }
    }

    fn names(&self, node: Node) -> Vec<String> {
        let field = |name| Some(self.text(node.child_by_field_name(name)?));
        if node.kind() == "impl_item" {
            let names = ["type", "trait"].into_iter().filter_map(field);
            return names.map(|name| base_type_name(name).to_string()).collect();
        }
        field("name").map(str::to_string).into_iter().collect()
    }

    /// `#[test]`, `#[tokio::test]` and the like, but not `#[cfg(test)]`.
    fn is_test_attribute(&self, attribute: Node) -> bool {
        let text = self.text(attribute);
        let path = text.trim_start_matches(['#', '[', ' ']);
        let end = path.find(['(', ']', '=', ' ']).unwrap_or(path.len());
        path[..end].ends_with("test")
    }

    fn is_named_like_a_test(&self, kind: &str, name: &str) -> bool {
        match self.lang {
            Lang::Python => kind == "def" && name.starts_with("test"),
            Lang::Go => kind == "func" && name.starts_with("Test"),
            _ => false,
        }
    }

    fn signature(&self, node: Node) -> String {
        let end = body_start(node).unwrap_or(node.end_byte());
        let mut line = String::new();
        let mut left = SIGNATURE_LIMIT;
        for word in self.source[node.start_byte()..end].split_whitespace() {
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
    fn shape(&self, node: Node) -> String {
        let bodyless = self.rules.without_body.contains(&node.kind());
        let body = body_start(node).filter(|_| bodyless);
        let mut tokens = Vec::new();
        self.tokens(node, body.unwrap_or(node.end_byte()), &mut tokens);
        tokens.join(" ")
    }

    fn tokens<'s>(&'s self, node: Node, end: usize, tokens: &mut Vec<&'s str>) {
        if node.start_byte() >= end {
            return;
        }
        if node.child_count() == 0 {
            if !matches!(node.kind(), "line_comment" | "block_comment" | "comment") {
                tokens.push(self.text(node));
            }
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.tokens(child, end, tokens);
        }
    }

    fn text(&self, node: Node) -> &str {
        &self.source[node.byte_range()]
    }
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

    /// Name, innermost scope, kind and lines of each definition.
    fn found(source: &str, lang: Lang) -> Vec<String> {
        let found = definitions(source, lang).unwrap();
        assert!(!found.has_errors);
        let line = |item: &Definition| {
            let scope = item.scope.last().map(|names| names.join("+") + "/");
            let mark = [(item.is_test, " test"), (item.is_local, " local")];
            let marks: String = mark.iter().filter(|(on, _)| *on).map(|(_, m)| *m).collect();
            let (names, lines) = (item.names.join("+"), &item.lines);
            let scope = scope.unwrap_or_default();
            format!("{} {scope}{names} {lines:?}{marks}", item.kind)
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
                "impl Gate+Check 3..=8",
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
            "variable Gate/inner 2..=2 local",
            "method Gate/pass 3..=3",
            "variable LIMIT 5..=5",
        ];
        assert_eq!(found(source, Lang::TypeScript), expected);
        let source = "function go() { let a = 1; }\nconst f = async () => 1;\n";
        assert_eq!(
            found(source, Lang::JavaScript),
            [
                "function go 1..=1",
                "variable a 1..=1 local",
                "variable f 2..=2",
            ]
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
        assert_eq!(found.items[0].names, ["whole"]);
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
