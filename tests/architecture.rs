//! Check direct module dependencies without matching comments, literals or local variables.
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use syn::{
    UseTree,
    visit::{self, Visit},
};

#[derive(Default)]
struct Imports {
    modules: BTreeSet<String>,
    depth: usize,
}

impl Imports {
    fn root(&mut self, tree: &UseTree) {
        match tree {
            UseTree::Group(group) => group.items.iter().for_each(|item| self.root(item)),
            UseTree::Path(p) => {
                self.modules.insert(p.ident.to_string());
            }
            UseTree::Name(n) => {
                self.modules.insert(n.ident.to_string());
            }
            UseTree::Rename(r) => {
                self.modules.insert(r.ident.to_string());
            }
            UseTree::Glob(_) => panic!("avoid wildcard imports at the crate root"),
        }
    }
}

impl<'ast> Visit<'ast> for Imports {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        self.depth += 1;
        visit::visit_item_mod(self, module);
        self.depth -= 1;
    }

    fn visit_use_path(&mut self, path: &'ast syn::UsePath) {
        if path.ident == "crate" || (path.ident == "super" && self.depth == 1) {
            self.root(&path.tree);
        } else if path.ident == "super" {
            self.depth -= 1;
            visit::visit_use_path(self, path);
            self.depth += 1;
        } else {
            visit::visit_use_path(self, path);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut segments = path.segments.iter().peekable();
        let mut parents = 0;
        while segments.next_if(|s| s.ident == "super").is_some() {
            parents += 1;
        }
        if (parents == self.depth || segments.next_if(|s| s.ident == "crate").is_some())
            && let Some(dep) = segments.next()
        {
            self.modules.insert(dep.ident.to_string());
        }
        visit::visit_path(self, path);
    }
}

fn check(path: &Path, allowed: &[&str], depth: usize) {
    let source = fs::read_to_string(path).unwrap();
    let mut imports = Imports {
        depth,
        ..Imports::default()
    };
    imports.visit_file(&syn::parse_file(&source).unwrap());
    for dep in imports.modules {
        assert!(
            allowed.contains(&dep.as_str()),
            "{} must not depend on crate::{dep}",
            path.display()
        );
    }
    // A folder module keeps its children next to mod.rs; a file module keeps them in name/.
    let dir = if path.ends_with("mod.rs") {
        path.parent().unwrap().to_path_buf()
    } else {
        path.with_extension("")
    };
    if dir.is_dir() {
        for entry in fs::read_dir(dir).unwrap() {
            let file = entry.unwrap().path();
            if file != path && file.extension().is_some_and(|ext| ext == "rs") {
                check(&file, allowed, depth + 1);
            }
        }
    }
}

/// The entry file of a module under src/, stored either as `name.rs` or as `name/mod.rs`.
fn source(module: &str) -> PathBuf {
    let file = Path::new("src").join(module).with_extension("rs");
    if file.is_file() {
        file
    } else {
        Path::new("src").join(module).join("mod.rs")
    }
}

#[test]
fn core_dependency_boundaries() {
    for (module, allowed) in [
        ("journal", &[][..]),
        ("message", &[]),
        ("mail", &["cancel", "message"]),
        ("chat", &["cancel", "codex", "config", "message"]),
        ("session", &["catalog", "config", "journal", "message"]),
        ("shell", &["cancel", "session"]),
    ] {
        check(&source(module), allowed, 1);
    }
}

#[test]
fn extracts_grouped_aliased_and_qualified_paths() {
    let source = r#"use crate::{chat as model, session::Session};
        mod nested { use super::{Local, super::mail}; fn run() { super::super::tui::run(); } }
        fn run() { crate::runner::start(); let _ = "crate::ignored"; }"#;
    let mut imports = Imports {
        depth: 1,
        ..Imports::default()
    };
    imports.visit_file(&syn::parse_file(source).unwrap());
    assert_eq!(
        imports.modules,
        ["chat", "mail", "runner", "session", "tui"]
            .map(str::to_owned)
            .into()
    );
}
