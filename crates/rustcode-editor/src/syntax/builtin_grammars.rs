//! Built-in core TextMate grammars covering 45+ common programming & config languages,
//! embedded from `resources/default-grammars/*.tmLanguage.json`.
//!
//! Together with the 14 hand-written fast tokenizers in `syntax/`, this provides 58
//! first-class languages (including distinct `javascriptreact`, `typescriptreact`, `jsonc`,
//! `scss`, and `less`) plus shared `source.*` scopes for cross-grammar includes.

#![forbid(unsafe_code)]

use crate::syntax::textmate::TextMateGrammar;
use crate::syntax::tm_engine::TextMateRepository;
use std::sync::{Arc, OnceLock};

pub struct BuiltinGrammarSpec {
    pub language_id: &'static str,
    pub scope_name: &'static str,
    pub numeric_id: u8,
    pub extensions: &'static [&'static str],
    pub json: &'static str,
}

/// Supplemental TextMate grammar JSONs registered into `TextMateRepository` so external
/// `include: "source.css"` / `"source.js"` / `"source.ts"` resolve cleanly.
pub const EMBEDDED_SCOPE_GRAMMARS: &[(&str, &str)] = &[
    (
        "source.css",
        include_str!("../../../../resources/default-grammars/_embed_css.tmLanguage.json"),
    ),
    (
        "source.js",
        include_str!("../../../../resources/default-grammars/_embed_js.tmLanguage.json"),
    ),
    (
        "source.ts",
        include_str!("../../../../resources/default-grammars/_embed_ts.tmLanguage.json"),
    ),
];

/// All 44 additional built-in TextMate core language grammars (numeric IDs 14..=57).
pub const BUILTIN_TEXTMATE_GRAMMARS: &[BuiltinGrammarSpec] = &[
    BuiltinGrammarSpec {
        language_id: "javascriptreact",
        scope_name: "source.js.jsx",
        numeric_id: 14,
        extensions: &["jsx"],
        json: include_str!("../../../../resources/default-grammars/javascriptreact.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "typescriptreact",
        scope_name: "source.tsx",
        numeric_id: 15,
        extensions: &["tsx"],
        json: include_str!("../../../../resources/default-grammars/typescriptreact.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "jsonc",
        scope_name: "source.json.comments",
        numeric_id: 16,
        extensions: &["jsonc", "code-workspace", "code-snippets"],
        json: include_str!("../../../../resources/default-grammars/jsonc.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "scss",
        scope_name: "source.css.scss",
        numeric_id: 17,
        extensions: &["scss"],
        json: include_str!("../../../../resources/default-grammars/scss.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "less",
        scope_name: "source.css.less",
        numeric_id: 18,
        extensions: &["less"],
        json: include_str!("../../../../resources/default-grammars/less.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "csharp",
        scope_name: "source.cs",
        numeric_id: 19,
        extensions: &["cs", "csx", "cake"],
        json: include_str!("../../../../resources/default-grammars/csharp.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "java",
        scope_name: "source.java",
        numeric_id: 20,
        extensions: &["java", "jav"],
        json: include_str!("../../../../resources/default-grammars/java.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "kotlin",
        scope_name: "source.kotlin",
        numeric_id: 21,
        extensions: &["kt", "kts"],
        json: include_str!("../../../../resources/default-grammars/kotlin.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "swift",
        scope_name: "source.swift",
        numeric_id: 22,
        extensions: &["swift"],
        json: include_str!("../../../../resources/default-grammars/swift.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "ruby",
        scope_name: "source.ruby",
        numeric_id: 23,
        extensions: &["rb", "rbx", "rjs", "gemspec", "rake", "ru", "erb"],
        json: include_str!("../../../../resources/default-grammars/ruby.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "php",
        scope_name: "source.php",
        numeric_id: 24,
        extensions: &["php", "php4", "php5", "phtml", "ctp"],
        json: include_str!("../../../../resources/default-grammars/php.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "xml",
        scope_name: "text.xml",
        numeric_id: 25,
        extensions: &[
            "xml", "xsd", "xsl", "xslt", "svg", "plist", "csproj", "fsproj", "vbproj", "props",
            "targets", "xaml", "fxml", "wsdl", "rss", "atom", "dtd", "xlf", "xliff", "nuspec",
            "iml",
        ],
        json: include_str!("../../../../resources/default-grammars/xml.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "sql",
        scope_name: "source.sql",
        numeric_id: 26,
        extensions: &["sql", "dsql", "ddl", "dml", "psql"],
        json: include_str!("../../../../resources/default-grammars/sql.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "shellscript",
        scope_name: "source.shell",
        numeric_id: 27,
        extensions: &[
            "sh", "bash", "zsh", "ksh", "csh", "tcsh", "fish", "ebuild", "bashrc", "zshrc",
            "profile",
        ],
        json: include_str!("../../../../resources/default-grammars/shellscript.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "powershell",
        scope_name: "source.powershell",
        numeric_id: 28,
        extensions: &["ps1", "psm1", "psd1", "pssc", "psrc"],
        json: include_str!("../../../../resources/default-grammars/powershell.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "bat",
        scope_name: "source.batchfile",
        numeric_id: 29,
        extensions: &["bat", "cmd"],
        json: include_str!("../../../../resources/default-grammars/bat.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "dockerfile",
        scope_name: "source.dockerfile",
        numeric_id: 30,
        extensions: &["dockerfile", "containerfile"],
        json: include_str!("../../../../resources/default-grammars/dockerfile.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "makefile",
        scope_name: "source.makefile",
        numeric_id: 31,
        extensions: &["mk", "mak", "make"],
        json: include_str!("../../../../resources/default-grammars/makefile.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "cmake",
        scope_name: "source.cmake",
        numeric_id: 32,
        extensions: &["cmake"],
        json: include_str!("../../../../resources/default-grammars/cmake.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "lua",
        scope_name: "source.lua",
        numeric_id: 33,
        extensions: &["lua"],
        json: include_str!("../../../../resources/default-grammars/lua.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "perl",
        scope_name: "source.perl",
        numeric_id: 34,
        extensions: &["pl", "pm", "pod", "t", "psgi"],
        json: include_str!("../../../../resources/default-grammars/perl.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "r",
        scope_name: "source.r",
        numeric_id: 35,
        extensions: &["r", "rhistory", "rprofile", "rt", "rmd"],
        json: include_str!("../../../../resources/default-grammars/r.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "dart",
        scope_name: "source.dart",
        numeric_id: 36,
        extensions: &["dart"],
        json: include_str!("../../../../resources/default-grammars/dart.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "elixir",
        scope_name: "source.elixir",
        numeric_id: 37,
        extensions: &["ex", "exs"],
        json: include_str!("../../../../resources/default-grammars/elixir.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "erlang",
        scope_name: "source.erlang",
        numeric_id: 38,
        extensions: &["erl", "hrl", "escript"],
        json: include_str!("../../../../resources/default-grammars/erlang.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "haskell",
        scope_name: "source.haskell",
        numeric_id: 39,
        extensions: &["hs", "lhs", "hsc"],
        json: include_str!("../../../../resources/default-grammars/haskell.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "scala",
        scope_name: "source.scala",
        numeric_id: 40,
        extensions: &["scala", "sc", "sbt"],
        json: include_str!("../../../../resources/default-grammars/scala.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "zig",
        scope_name: "source.zig",
        numeric_id: 41,
        extensions: &["zig", "zon"],
        json: include_str!("../../../../resources/default-grammars/zig.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "nix",
        scope_name: "source.nix",
        numeric_id: 42,
        extensions: &["nix"],
        json: include_str!("../../../../resources/default-grammars/nix.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "proto",
        scope_name: "source.proto",
        numeric_id: 43,
        extensions: &["proto"],
        json: include_str!("../../../../resources/default-grammars/proto.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "graphql",
        scope_name: "source.graphql",
        numeric_id: 44,
        extensions: &["graphql", "gql"],
        json: include_str!("../../../../resources/default-grammars/graphql.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "ini",
        scope_name: "source.ini",
        numeric_id: 45,
        extensions: &["ini", "cfg", "conf", "prefs", "pro", "editorconfig"],
        json: include_str!("../../../../resources/default-grammars/ini.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "properties",
        scope_name: "source.properties",
        numeric_id: 46,
        extensions: &["properties", "env"],
        json: include_str!("../../../../resources/default-grammars/properties.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "diff",
        scope_name: "source.diff",
        numeric_id: 47,
        extensions: &["diff", "patch", "rej"],
        json: include_str!("../../../../resources/default-grammars/diff.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "latex",
        scope_name: "text.tex.latex",
        numeric_id: 48,
        extensions: &["tex", "ltx", "ctx", "sty", "cls", "bib"],
        json: include_str!("../../../../resources/default-grammars/latex.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "hcl",
        scope_name: "source.hcl",
        numeric_id: 49,
        extensions: &["hcl", "tf", "tfvars", "nomad"],
        json: include_str!("../../../../resources/default-grammars/hcl.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "solidity",
        scope_name: "source.solidity",
        numeric_id: 50,
        extensions: &["sol"],
        json: include_str!("../../../../resources/default-grammars/solidity.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "groovy",
        scope_name: "source.groovy",
        numeric_id: 51,
        extensions: &["groovy", "gvy", "gradle", "jenkinsfile", "nf"],
        json: include_str!("../../../../resources/default-grammars/groovy.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "ignore",
        scope_name: "source.ignore",
        numeric_id: 52,
        extensions: &[
            "gitignore",
            "dockerignore",
            "npmignore",
            "eslintignore",
            "prettierignore",
            "hgignore",
            "gitattributes",
            "gitmodules",
        ],
        json: include_str!("../../../../resources/default-grammars/ignore.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "clojure",
        scope_name: "source.clojure",
        numeric_id: 53,
        extensions: &["clj", "cljs", "cljc", "cljx", "clojure", "edn"],
        json: include_str!("../../../../resources/default-grammars/clojure.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "fsharp",
        scope_name: "source.fsharp",
        numeric_id: 54,
        extensions: &["fs", "fsi", "fsx", "fsscript"],
        json: include_str!("../../../../resources/default-grammars/fsharp.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "ocaml",
        scope_name: "source.ocaml",
        numeric_id: 55,
        extensions: &["ml", "mli"],
        json: include_str!("../../../../resources/default-grammars/ocaml.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "objective-c",
        scope_name: "source.objc",
        numeric_id: 56,
        extensions: &["m"],
        json: include_str!("../../../../resources/default-grammars/objective-c.tmLanguage.json"),
    },
    BuiltinGrammarSpec {
        language_id: "objective-cpp",
        scope_name: "source.objcpp",
        numeric_id: 57,
        extensions: &["mm"],
        json: include_str!("../../../../resources/default-grammars/objective-cpp.tmLanguage.json"),
    },
];

/// Return process-cached built-in TextMate grammars and their shared base repository
/// so `GrammarRegistry::new()` avoids repeated JSON parsing across instances.
pub(crate) fn cached_builtin_grammars() -> &'static Vec<Arc<TextMateGrammar>> {
    static CACHE: OnceLock<Vec<Arc<TextMateGrammar>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let base_repo = Arc::new(TextMateRepository::new());
        for &(scope, json_str) in EMBEDDED_SCOPE_GRAMMARS {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) {
                base_repo.register_grammar(scope, val);
            }
        }
        for spec in BUILTIN_TEXTMATE_GRAMMARS {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(spec.json) {
                base_repo.register_grammar(spec.scope_name, val);
            }
        }
        BUILTIN_TEXTMATE_GRAMMARS
            .iter()
            .filter_map(|spec| {
                TextMateGrammar::from_json_str_builtin(
                    spec.json,
                    spec.language_id,
                    spec.extensions,
                    spec.numeric_id,
                    Some(Arc::clone(&base_repo)),
                )
                .ok()
                .map(Arc::new)
            })
            .collect()
    })
}

/// Seed a per-registry [`TextMateRepository`] with all built-in grammar JSON definitions
/// so extension grammars can `include: "source.*"` any built-in scope.
pub(crate) fn seed_repository_with_builtins(repo: &TextMateRepository) {
    static PARSED_SCOPES: OnceLock<Vec<(String, serde_json::Value)>> = OnceLock::new();
    let entries = PARSED_SCOPES.get_or_init(|| {
        let mut list = Vec::with_capacity(
            EMBEDDED_SCOPE_GRAMMARS.len() + BUILTIN_TEXTMATE_GRAMMARS.len(),
        );
        for &(scope, json_str) in EMBEDDED_SCOPE_GRAMMARS {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) {
                list.push((scope.to_string(), val));
            }
        }
        for spec in BUILTIN_TEXTMATE_GRAMMARS {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(spec.json) {
                list.push((spec.scope_name.to_string(), val));
            }
        }
        list
    });
    for (scope, val) in entries {
        repo.register_grammar(scope.clone(), val.clone());
    }
}
