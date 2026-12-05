//! Grammar registry for looking up language tokenizers by ID, scope name, filename, or file path.
//!
//! Ships 58 built-in languages (14 fast hand-written grammars + 44 embedded core TextMate grammars
//! covering distinct `javascriptreact`/`typescriptreact`/`jsonc`/`scss`/`less`, C#, Java, Kotlin,
//! Swift, Ruby, PHP, XML, SQL, Shell/Bash, PowerShell, Batch, Dockerfile, Makefile, CMake, Lua,
//! Perl, R, Dart, Elixir, Erlang, Haskell, Scala, Zig, Nix, Protobuf, GraphQL, INI, Properties,
//! Diff, LaTeX, HCL/Terraform, Solidity, Groovy, Ignore, Clojure, F#, OCaml, Objective-C/C++),
//! plus a shared [`TextMateRepository`] for cross-grammar `source.*` includes and injections.

#![forbid(unsafe_code)]

use crate::syntax::builtin_grammars::{cached_builtin_grammars, seed_repository_with_builtins};
use crate::syntax::c::CGrammar;
use crate::syntax::cpp::CppGrammar;
use crate::syntax::css::CssGrammar;
use crate::syntax::go::GoGrammar;
use crate::syntax::html::HtmlGrammar;
use crate::syntax::javascript::{JavaScriptGrammar, TypeScriptGrammar};
use crate::syntax::json::JsonGrammar;
use crate::syntax::markdown::MarkdownGrammar;
use crate::syntax::python::PythonGrammar;
use crate::syntax::rust::RustGrammar;
use crate::syntax::scope::{Grammar, GrammarState, SyntaxScope, TokenSpan};
use crate::syntax::textmate::TextMateGrammar;
use crate::syntax::tm_engine::TextMateRepository;
use crate::syntax::toml::TomlGrammar;
use crate::syntax::yaml::YamlGrammar;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub struct PlainTextGrammar;

impl Grammar for PlainTextGrammar {
    fn language_id(&self) -> &'static str {
        "plaintext"
    }

    fn numeric_id(&self) -> u8 {
        0
    }

    fn file_extensions(&self) -> &'static [&'static str] {
        &["txt", "text", "log"]
    }

    fn tokenize_line(
        &self,
        line: &str,
        _state: Option<&GrammarState>,
    ) -> (Vec<TokenSpan>, Option<GrammarState>) {
        if line.is_empty() {
            (Vec::new(), None)
        } else {
            (
                vec![TokenSpan::new(0, line.len(), SyntaxScope::Plain, 0)],
                None,
            )
        }
    }
}

pub struct GrammarRegistry {
    grammars_by_id: RwLock<HashMap<String, Arc<dyn Grammar>>>,
    grammars_by_ext: RwLock<HashMap<String, Arc<dyn Grammar>>>,
    grammars_by_scope: RwLock<HashMap<String, Arc<dyn Grammar>>>,
    builtin_tm_by_scope: RwLock<HashMap<String, Arc<TextMateGrammar>>>,
    language_configs: RwLock<HashMap<String, crate::language_config::LanguageConfiguration>>,
    tm_repository: Arc<TextMateRepository>,
    default_grammar: Arc<dyn Grammar>,
}

impl Default for GrammarRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GrammarRegistry {
    pub fn new() -> Self {
        let default_grammar: Arc<dyn Grammar> = Arc::new(PlainTextGrammar);
        let tm_repository = Arc::new(TextMateRepository::new());
        let mut registry = Self {
            grammars_by_id: RwLock::new(HashMap::new()),
            grammars_by_ext: RwLock::new(HashMap::new()),
            grammars_by_scope: RwLock::new(HashMap::new()),
            builtin_tm_by_scope: RwLock::new(HashMap::new()),
            language_configs: RwLock::new(HashMap::new()),
            tm_repository,
            default_grammar,
        };

        // 1. Register the 14 existing fast built-in grammars (numeric IDs 0..=13)
        registry.register(Arc::new(RustGrammar));
        registry.register(Arc::new(JavaScriptGrammar));
        registry.register(Arc::new(TypeScriptGrammar));
        registry.register(Arc::new(PythonGrammar));
        registry.register(Arc::new(JsonGrammar));
        registry.register(Arc::new(MarkdownGrammar));
        registry.register(Arc::new(GoGrammar));
        registry.register(Arc::new(CGrammar));
        registry.register(Arc::new(CppGrammar));
        registry.register(Arc::new(HtmlGrammar));
        registry.register(Arc::new(CssGrammar));
        registry.register(Arc::new(TomlGrammar));
        registry.register(Arc::new(YamlGrammar));
        registry.register(Arc::new(PlainTextGrammar));

        // 2. Register the 44 embedded core TextMate grammars (distinct jsx/tsx/jsonc/scss/less + 39 more)
        // Because these register AFTER JavaScript/TypeScript/Json/Css, extensions `.jsx`, `.tsx`,
        // `.jsonc`, `.scss`, `.less` resolve directly to their distinct VS Code language IDs!
        let mut by_id = registry.grammars_by_id.write();
        let mut by_ext = registry.grammars_by_ext.write();
        let mut by_scope = registry.grammars_by_scope.write();
        let mut builtin_tm = registry.builtin_tm_by_scope.write();
        for tm in cached_builtin_grammars() {
            let dyn_grammar: Arc<dyn Grammar> = tm.clone();
            by_id.insert(tm.language_id_str().to_string(), dyn_grammar.clone());
            by_scope.insert(tm.scope_name().to_string(), dyn_grammar.clone());
            builtin_tm.insert(tm.scope_name().to_string(), tm.clone());
            for ext in tm.extensions() {
                let norm = ext.trim_start_matches('.').to_ascii_lowercase();
                if !norm.is_empty() {
                    by_ext.insert(norm, dyn_grammar.clone());
                }
            }
        }
        drop(builtin_tm);
        drop(by_scope);
        drop(by_ext);
        drop(by_id);

        registry
    }

    /// Access the shared [`TextMateRepository`] for cross-grammar includes and injections.
    pub fn textmate_repository(&self) -> &Arc<TextMateRepository> {
        &self.tm_repository
    }

    fn ensure_repo_seeded(&self) {
        if self.tm_repository.generation() == 0 {
            seed_repository_with_builtins(&self.tm_repository);
        }
    }

    pub fn register(&mut self, grammar: Arc<dyn Grammar>) {
        self.register_shared(grammar);
    }

    pub fn register_shared(&self, grammar: Arc<dyn Grammar>) {
        let lang_id = grammar.language_id().to_string();
        let mut by_id = self.grammars_by_id.write();
        let mut by_ext = self.grammars_by_ext.write();
        by_id.insert(lang_id, grammar.clone());

        if let Some(scope) = grammar.scope_name() {
            self.grammars_by_scope
                .write()
                .insert(scope.to_string(), grammar.clone());
        }

        for ext in grammar.file_extensions() {
            let norm = ext.trim_start_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                by_ext.insert(norm, grammar.clone());
            }
        }
        for ext in grammar.dynamic_file_extensions() {
            let norm = ext.trim_start_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                by_ext.insert(norm, grammar.clone());
            }
        }
    }

    pub fn register_textmate(&mut self, grammar: Arc<TextMateGrammar>) {
        self.register_textmate_shared(grammar);
    }

    pub fn register_textmate_shared(&self, grammar: Arc<TextMateGrammar>) {
        self.ensure_repo_seeded();
        self.tm_repository
            .register_grammar(grammar.scope_name().to_string(), grammar.raw_json().clone());
        grammar.attach_repository(Arc::clone(&self.tm_repository));

        if grammar.injection_selector().is_some() || !grammar.inject_to().is_empty() {
            self.rebind_builtin_targets_to_local_repo(grammar.inject_to());
        }

        let lang_id = grammar.language_id_str().to_string();
        let dyn_grammar: Arc<dyn Grammar> = grammar.clone();
        let mut by_id = self.grammars_by_id.write();
        let mut by_ext = self.grammars_by_ext.write();
        let mut by_scope = self.grammars_by_scope.write();

        // Only replace primary language entry if this is not a pure injection-only grammar
        let is_pure_injection =
            grammar.injection_selector().is_some() && !grammar.inject_to().is_empty() && by_id.contains_key(&lang_id);
        if !is_pure_injection {
            by_id.insert(lang_id, dyn_grammar.clone());
        }
        by_scope.insert(grammar.scope_name().to_string(), dyn_grammar.clone());
        for ext in grammar.extensions() {
            let norm = ext.trim_start_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                by_ext.insert(norm, dyn_grammar.clone());
            }
        }
    }

    /// Register an injection grammar (`injectionSelector` + `injectTo`) into the shared
    /// [`TextMateRepository`] so matching target grammars (including built-in TextMate grammars)
    /// automatically pick it up.
    pub fn register_textmate_injection(
        &self,
        scope_name: &str,
        target_scopes: &[String],
        raw_json: serde_json::Value,
    ) {
        self.ensure_repo_seeded();
        self.tm_repository
            .register_injection(scope_name, target_scopes, raw_json);
        self.rebind_builtin_targets_to_local_repo(target_scopes);
    }

    fn rebind_builtin_targets_to_local_repo(&self, target_scopes: &[String]) {
        let to_fork: Vec<Arc<TextMateGrammar>> = {
            let builtins = self.builtin_tm_by_scope.read();
            if target_scopes.is_empty() {
                builtins.values().cloned().collect()
            } else {
                target_scopes
                    .iter()
                    .filter_map(|sc| builtins.get(sc).cloned())
                    .collect()
            }
        };
        if to_fork.is_empty() {
            return;
        }
        let mut by_id = self.grammars_by_id.write();
        let mut by_ext = self.grammars_by_ext.write();
        let mut by_scope = self.grammars_by_scope.write();
        let mut builtins = self.builtin_tm_by_scope.write();
        for orig in to_fork {
            let forked = Arc::new(orig.fork_with_repository(Arc::clone(&self.tm_repository)));
            let dyn_g: Arc<dyn Grammar> = forked.clone();
            by_id.insert(forked.language_id_str().to_string(), dyn_g.clone());
            by_scope.insert(forked.scope_name().to_string(), dyn_g.clone());
            builtins.insert(forked.scope_name().to_string(), forked.clone());
            for ext in forked.extensions() {
                let norm = ext.trim_start_matches('.').to_ascii_lowercase();
                if !norm.is_empty() {
                    by_ext.insert(norm, dyn_g.clone());
                }
            }
        }
    }

    pub fn register_textmate_from_file(
        &self,
        language_id: &str,
        grammar_path: &Path,
        extensions: &[String],
    ) -> Result<(), String> {
        let ext_refs: Vec<&str> = extensions.iter().map(String::as_str).collect();
        let grammar = TextMateGrammar::from_file(grammar_path, language_id, &ext_refs)?;
        self.register_textmate_shared(Arc::new(grammar));
        Ok(())
    }

    pub fn has_language(&self, lang_id: &str) -> bool {
        self.grammars_by_id.read().contains_key(lang_id)
    }

    pub fn registered_language_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.grammars_by_id.read().keys().cloned().collect();
        ids.sort();
        ids
    }

    pub fn register_language_extensions(&self, lang_id: &str, extensions: &[String]) {
        let grammar = self.grammars_by_id.read().get(lang_id).cloned();
        if let Some(grammar) = grammar {
            let mut by_ext = self.grammars_by_ext.write();
            for ext in extensions {
                let norm = ext.trim_start_matches('.').to_ascii_lowercase();
                if !norm.is_empty() {
                    by_ext.insert(norm, grammar.clone());
                }
            }
        }
    }

    pub fn get_by_id(&self, lang_id: &str) -> Option<Arc<dyn Grammar>> {
        self.grammars_by_id.read().get(lang_id).cloned()
    }

    pub fn get_by_scope_name(&self, scope_name: &str) -> Option<Arc<dyn Grammar>> {
        self.grammars_by_scope.read().get(scope_name).cloned()
    }

    /// Resolve a grammar for a file path using:
    /// 1. Exact/pattern filename detection (`Dockerfile`, `Makefile`, `CMakeLists.txt`,
    ///    `.gitignore`, `.env`, `Cargo.lock`, `Jenkinsfile`, `tsconfig.json`, etc.)
    /// 2. Registered extension mapping (custom extension overrides + distinct built-ins)
    /// 3. Fallback via [`rustcode_base::map_path_to_lang_id`] -> `get_by_id`
    pub fn get_for_path(&self, path: &Path) -> Arc<dyn Grammar> {
        // 1. Filename-specific detection (Dockerfile, Makefile, CMakeLists.txt, .gitignore, .env, Cargo.lock, Jenkinsfile, ...)
        if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
            if let Some(lang_id) = rustcode_base::map_filename_to_lang_id(file_name) {
                if let Some(g) = self.grammars_by_id.read().get(lang_id) {
                    return g.clone();
                }
            }
        }
        // 2. Registered extension map (includes live extension contributions + distinct built-ins)
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if let Some(g) = self.grammars_by_ext.read().get(&ext.to_ascii_lowercase()) {
                return g.clone();
            }
        }
        // 3. Path-based canonical lookup fallback
        if let Some(path_str) = path.to_str() {
            let lang_id = rustcode_base::map_path_to_lang_id(path_str);
            if lang_id != "plaintext" {
                if let Some(g) = self.grammars_by_id.read().get(lang_id) {
                    return g.clone();
                }
            }
        }
        self.default_grammar.clone()
    }

    /// Register an extension or user-provided `language-configuration.json` override for `language_id`.
    pub fn register_language_config(
        &self,
        language_id: &str,
        cfg: crate::language_config::LanguageConfiguration,
    ) {
        self.language_configs
            .write()
            .insert(language_id.to_string(), cfg);
    }

    /// Parse and register a `language-configuration.json` (JSONC) string for `language_id`.
    pub fn register_language_config_from_json(
        &self,
        language_id: &str,
        json: &str,
    ) -> Result<(), String> {
        let cfg = crate::language_config::LanguageConfiguration::from_json_str(json)?;
        self.register_language_config(language_id, cfg);
        Ok(())
    }

    /// Load and register a `language-configuration.json` file from disk for `language_id`.
    pub fn register_language_config_from_file(
        &self,
        language_id: &str,
        path: &Path,
    ) -> Result<(), String> {
        let cfg = crate::language_config::LanguageConfiguration::from_file(path)?;
        self.register_language_config(language_id, cfg);
        Ok(())
    }

    /// Look up the effective [`LanguageConfiguration`] for `language_id`, checking
    /// extension-registered overrides first and falling back to built-in language configs.
    pub fn language_config(
        &self,
        language_id: &str,
    ) -> Option<crate::language_config::LanguageConfiguration> {
        if let Some(cfg) = self.language_configs.read().get(language_id) {
            return Some(cfg.clone());
        }
        crate::language_config::LanguageConfigurationRegistry::get_builtin(language_id).cloned()
    }

    /// Look up the effective [`LanguageConfiguration`] for a file path or filename.
    pub fn language_config_for_path(
        &self,
        path: &Path,
    ) -> Option<crate::language_config::LanguageConfiguration> {
        let lang_id = rustcode_base::map_path_to_lang_id(&path.to_string_lossy());
        self.language_config(lang_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_grammar_registry_lookups_55_plus_languages_and_filenames() {
        let registry = GrammarRegistry::new();
        assert!(
            registry.grammars_by_id.read().len() >= 55,
            "expected at least 55 registered languages, got {}",
            registry.grammars_by_id.read().len()
        );

        // Preserve original 14 numeric IDs
        assert_eq!(registry.get_by_id("plaintext").unwrap().numeric_id(), 0);
        assert_eq!(registry.get_by_id("rust").unwrap().numeric_id(), 1);
        assert_eq!(registry.get_by_id("javascript").unwrap().numeric_id(), 2);
        assert_eq!(registry.get_by_id("typescript").unwrap().numeric_id(), 3);
        assert_eq!(registry.get_by_id("python").unwrap().numeric_id(), 4);
        assert_eq!(registry.get_by_id("json").unwrap().numeric_id(), 5);
        assert_eq!(registry.get_by_id("markdown").unwrap().numeric_id(), 6);
        assert_eq!(registry.get_by_id("go").unwrap().numeric_id(), 7);
        assert_eq!(registry.get_by_id("c").unwrap().numeric_id(), 8);
        assert_eq!(registry.get_by_id("cpp").unwrap().numeric_id(), 9);
        assert_eq!(registry.get_by_id("html").unwrap().numeric_id(), 10);
        assert_eq!(registry.get_by_id("css").unwrap().numeric_id(), 11);
        assert_eq!(registry.get_by_id("toml").unwrap().numeric_id(), 12);
        assert_eq!(registry.get_by_id("yaml").unwrap().numeric_id(), 13);

        // Distinct language IDs for jsx/tsx/jsonc/scss/less
        assert_eq!(registry.get_for_path(Path::new("app.jsx")).language_id(), "javascriptreact");
        assert_eq!(registry.get_for_path(Path::new("app.tsx")).language_id(), "typescriptreact");
        assert_eq!(registry.get_for_path(Path::new("settings.jsonc")).language_id(), "jsonc");
        assert_eq!(registry.get_for_path(Path::new("theme.scss")).language_id(), "scss");
        assert_eq!(registry.get_for_path(Path::new("base.less")).language_id(), "less");

        // Filename detection (extensionless, dotfiles, patterns)
        assert_eq!(registry.get_for_path(Path::new("Dockerfile")).language_id(), "dockerfile");
        assert_eq!(registry.get_for_path(Path::new("docker/Dockerfile.prod")).language_id(), "dockerfile");
        assert_eq!(registry.get_for_path(Path::new("Makefile")).language_id(), "makefile");
        assert_eq!(registry.get_for_path(Path::new("GNUmakefile")).language_id(), "makefile");
        assert_eq!(registry.get_for_path(Path::new("CMakeLists.txt")).language_id(), "cmake");
        assert_eq!(registry.get_for_path(Path::new(".gitignore")).language_id(), "ignore");
        assert_eq!(registry.get_for_path(Path::new(".env")).language_id(), "properties");
        assert_eq!(registry.get_for_path(Path::new(".env.production")).language_id(), "properties");
        assert_eq!(registry.get_for_path(Path::new("Cargo.lock")).language_id(), "toml");
        assert_eq!(registry.get_for_path(Path::new("Jenkinsfile")).language_id(), "groovy");
        assert_eq!(registry.get_for_path(Path::new("tsconfig.json")).language_id(), "jsonc");
        assert_eq!(registry.get_for_path(Path::new("Rakefile")).language_id(), "ruby");

        // Core 45+ languages by path
        for (path, expected) in [
            ("src/main.rs", "rust"),
            ("script.py", "python"),
            ("package.json", "json"),
            ("README.md", "markdown"),
            ("main.go", "go"),
            ("driver.c", "c"),
            ("driver.h", "c"),
            ("engine.cpp", "cpp"),
            ("api.HPP", "cpp"),
            ("index.html", "html"),
            ("styles.css", "css"),
            ("Cargo.toml", "toml"),
            ("ci.yaml", "yaml"),
            ("Program.cs", "csharp"),
            ("Main.java", "java"),
            ("App.kt", "kotlin"),
            ("View.swift", "swift"),
            ("server.rb", "ruby"),
            ("index.php", "php"),
            ("pom.xml", "xml"),
            ("schema.sql", "sql"),
            ("build.sh", "shellscript"),
            ("deploy.ps1", "powershell"),
            ("run.bat", "bat"),
            ("init.lua", "lua"),
            ("parse.pl", "perl"),
            ("analysis.r", "r"),
            ("main.dart", "dart"),
            ("app.ex", "elixir"),
            ("worker.erl", "erlang"),
            ("Main.hs", "haskell"),
            ("Server.scala", "scala"),
            ("main.zig", "zig"),
            ("flake.nix", "nix"),
            ("api.proto", "proto"),
            ("schema.graphql", "graphql"),
            ("config.ini", "ini"),
            ("app.properties", "properties"),
            ("fix.patch", "diff"),
            ("paper.tex", "latex"),
            ("main.tf", "hcl"),
            ("Token.sol", "solidity"),
            ("build.gradle", "groovy"),
            ("core.clj", "clojure"),
            ("Program.fs", "fsharp"),
            ("lexer.ml", "ocaml"),
            ("AppDelegate.m", "objective-c"),
            ("Bridge.mm", "objective-cpp"),
            ("notes.unknown", "plaintext"),
        ] {
            assert_eq!(
                registry.get_for_path(Path::new(path)).language_id(),
                expected,
                "mismatch for {path}"
            );
        }
    }

    #[test]
    fn test_all_builtin_grammars_tokenize_safely_and_emit_tokens() {
        let registry = GrammarRegistry::new();
        let samples: &[(&str, &str)] = &[
            ("javascriptreact", "const App = () => <Button label=\"ok\" />;"),
            ("typescriptreact", "const App: React.FC = () => <div />;"),
            ("jsonc", "{ \"key\": true } // comment"),
            ("scss", "$primary: #ff00aa; @mixin btn { color: $primary; }"),
            ("less", "@base: #f938ab; .box { color: @base; }"),
            ("csharp", "public class Foo { public int X => 42; }"),
            ("java", "@Override public String greet() { return \"hi\"; }"),
            ("kotlin", "suspend fun fetch(id: Int): String = \"ok\""),
            ("swift", "struct User { let name: String }"),
            ("ruby", "def greet(name) puts \"Hello #{name}\" end"),
            ("php", "<?php function add($a, $b) { return $a + $b; } ?>"),
            ("xml", "<project name=\"demo\"><!-- ok --></project>"),
            ("sql", "SELECT id, name FROM users WHERE active = TRUE;"),
            ("shellscript", "if [ -f \"$FILE\" ]; then echo \"ok\"; fi"),
            ("powershell", "function Get-Data { param($Name) return $true }"),
            ("bat", "@ECHO OFF\nSET FOO=bar"),
            ("dockerfile", "FROM rust:1.80 AS builder"),
            ("makefile", "all: build\n\t$(CC) main.c"),
            ("cmake", "cmake_minimum_required(VERSION 3.20)"),
            ("lua", "local function add(a, b) return a + b end"),
            ("perl", "my $x = 42; print \"val=$x\";"),
            ("r", "fn <- function(x) { return(TRUE) }"),
            ("dart", "Future<void> main() async { final x = 1; }"),
            ("elixir", "defmodule App do def run, do: :ok end"),
            ("erlang", "-module(app). start() -> ok."),
            ("haskell", "module Main where main = putStrLn \"hi\""),
            ("scala", "object Main { def run(): Unit = println(\"hi\") }"),
            ("zig", "const std = @import(\"std\"); pub fn main() void {}"),
            ("nix", "let x = 1; in { inherit x; ok = true; }"),
            ("proto", "syntax = \"proto3\"; message User { string id = 1; }"),
            ("graphql", "type Query { user(id: ID!): String }"),
            ("ini", "[section]\nkey = true"),
            ("properties", "APP_ENV=\"production\" # env"),
            ("diff", "@@ -1,2 +1,2 @@\n+added line"),
            ("latex", "\\begin{document} $x + y$ \\end{document}"),
            ("hcl", "resource \"aws_s3_bucket\" \"b\" { acl = \"private\" }"),
            ("solidity", "contract Vault { uint256 public balance; }"),
            ("groovy", "pipeline { agent any stages { stage('Build') {} } }"),
            ("ignore", "# comments\n!important.log\n*.tmp"),
            ("clojure", "(defn add [a b] (+ a b)) ; sum"),
            ("fsharp", "let rec fact n = if n <= 1 then 1 else n"),
            ("ocaml", "let rec fib n = match n with | 0 -> 0 | _ -> 1"),
            ("objective-c", "@interface Foo : NSObject @end"),
            ("objective-cpp", "@interface Bridge : NSObject @end class Cpp {};"),
        ];
        for &(lang, sample) in samples {
            let g = registry.get_by_id(lang).unwrap_or_else(|| panic!("missing {lang}"));
            let first_line = sample.lines().next().unwrap();
            let (toks, _) = g.tokenize_line(first_line, None);
            assert!(!toks.is_empty(), "{lang} emitted no tokens for {first_line:?}");
            for t in &toks {
                assert!(t.start < t.end && t.end <= first_line.len(), "{lang} bad span");
                assert!(first_line.is_char_boundary(t.start) && first_line.is_char_boundary(t.end));
            }
            // Malformed UTF-8 / emoji safety
            let nasty = "/* 🚀 café \"unclosed \\";
            let (mtoks, _) = g.tokenize_line(nasty, None);
            for t in &mtoks {
                assert!(t.start < t.end && t.end <= nasty.len());
                assert!(nasty.is_char_boundary(t.start) && nasty.is_char_boundary(t.end));
            }
        }
    }

    #[test]
    fn test_seven_new_grammars_safety_invariants() {
        let registry = GrammarRegistry::new();
        for lang in ["go", "c", "cpp", "html", "css", "toml", "yaml"] {
            let g = registry.get_by_id(lang).unwrap();
            for ws in ["", "\r", "   \t  ", "  \t\r"] {
                let (tokens, state) = g.tokenize_line(ws, None);
                assert!(tokens.is_empty(), "{lang} emitted tokens on whitespace {ws:?}");
                assert!(state.is_none(), "{lang} emitted state on whitespace {ws:?}");
            }

            let malformed = [
                "/* unclosed 🚀 café \\",
                "\"unclosed 🚀 \\",
                "'unclosed 🚀 \\",
                "<!-- 🚀 unclosed",
                "R\"(🚀 unclosed",
                "\"\"\"🚀 unclosed",
                "[[[ 🚀 <<< >>> ### --- :::",
            ];
            for line in malformed {
                let (tokens, _) = g.tokenize_line(line, None);
                for t in &tokens {
                    assert!(t.start < t.end, "{lang} zero/invalid span on {line:?}");
                    assert!(t.end <= line.len(), "{lang} out-of-bounds span on {line:?}");
                    assert!(line.is_char_boundary(t.start), "{lang} non-char-boundary start");
                    assert!(line.is_char_boundary(t.end), "{lang} non-char-boundary end");
                }
            }
        }
    }

    #[test]
    fn test_grammar_registry_live_textmate_registration_and_highlighting() {
        let registry = Arc::new(GrammarRegistry::new());
        assert!(registry.has_language("rust"));
        assert!(!registry.has_language("mylang"));

        registry.register_language_extensions("rust", &[".rlib_src".to_string(), "rsx".to_string()]);
        assert_eq!(registry.get_for_path(Path::new("demo.rlib_src")).language_id(), "rust");
        assert_eq!(registry.get_for_path(Path::new("demo.RSX")).language_id(), "rust");
        registry.register_language_extensions("nonexistent", &["nope".to_string()]);
        assert_eq!(registry.get_for_path(Path::new("file.nope")).language_id(), "plaintext");

        let dir = std::env::temp_dir().join(format!("rustcode_tm_live_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let tm_path = dir.join("mylang.tmLanguage.json");
        std::fs::write(
            &tm_path,
            r##"{
                "name": "MyLang",
                "scopeName": "source.mylang",
                "patterns": [
                    { "name": "keyword.control.mylang", "match": "\\b(when|emit|done)\\b" },
                    { "name": "string.quoted.double.mylang", "match": "\"[^\"]*\"" },
                    { "name": "comment.line.mylang", "match": "#.*$" }
                ]
            }"##,
        )
        .unwrap();

        registry
            .register_textmate_from_file("mylang", &tm_path, &[".mlg".to_string(), "myl".to_string()])
            .unwrap();

        assert!(registry.has_language("mylang"));
        assert_eq!(registry.get_by_id("mylang").unwrap().language_id(), "mylang");
        assert_eq!(registry.get_for_path(Path::new("app.mlg")).language_id(), "mylang");
        assert_eq!(registry.get_for_path(Path::new("app.MYL")).language_id(), "mylang");

        let theme = rustcode_platform::theme::ThemeService::default_dark_theme();
        let mut highlighter =
            crate::syntax::SyntaxHighlighter::for_language("mylang", theme, &registry);
        let line = "when \"hello\" # note";
        let tokens = highlighter.get_line_tokens(0, line);
        assert!(
            tokens
                .iter()
                .any(|t| t.scope == SyntaxScope::KeywordControl && &line[t.start..t.end] == "when"),
            "expected keyword token for 'when', got {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.scope == SyntaxScope::StringQuoted && &line[t.start..t.end] == "\"hello\""),
            "expected string token, got {tokens:?}"
        );
        assert!(
            tokens
                .iter()
                .any(|t| t.scope == SyntaxScope::CommentLine && &line[t.start..t.end] == "# note"),
            "expected comment token, got {tokens:?}"
        );

        registry.register_language_extensions("mylang", &[".mlg2".to_string()]);
        assert_eq!(registry.get_for_path(Path::new("more.mlg2")).language_id(), "mylang");

        // Live grammar injection targeting a built-in TextMate grammar (`source.sql`)
        registry.register_textmate_injection(
            "text.sql.todo",
            &["source.sql".to_string()],
            serde_json::json!({
                "scopeName": "text.sql.todo",
                "injectionSelector": "L:comment",
                "patterns": [{ "match": "\\bTODO\\b", "name": "keyword.other.todo" }]
            }),
        );
        let sql_grammar = registry.get_by_id("sql").unwrap();
        let sql_line = "/* TODO: optimize query */";
        let (sql_toks, _) = sql_grammar.tokenize_line(sql_line, None);
        assert!(
            sql_toks.iter().any(|t| &sql_line[t.start..t.end] == "TODO"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("keyword.other.todo"))),
            "expected injected TODO token in built-in SQL grammar, got {sql_toks:?}"
        );

        // Registering an injection grammar via `register_textmate_shared` / `register_textmate_from_file`
        // must also rebind built-in target grammars to the local repository.
        let reg2 = GrammarRegistry::new();
        let inj_grammar = Arc::new(
            TextMateGrammar::from_json_str(
                r##"{
                    "scopeName": "text.sql.fixme",
                    "injectTo": ["source.sql"],
                    "injectionSelector": "L:comment",
                    "patterns": [{ "match": "\\bFIXME\\b", "name": "keyword.other.fixme" }]
                }"##,
                "sql",
                &[],
            )
            .unwrap(),
        );
        reg2.register_textmate_shared(inj_grammar);
        let sql2 = reg2.get_by_id("sql").unwrap();
        let sql_line2 = "/* FIXME: add index */";
        let (sql_toks2, _) = sql2.tokenize_line(sql_line2, None);
        assert!(
            sql_toks2.iter().any(|t| &sql_line2[t.start..t.end] == "FIXME"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("keyword.other.fixme"))),
            "expected injection via register_textmate_shared to reach built-in SQL grammar, got {sql_toks2:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
