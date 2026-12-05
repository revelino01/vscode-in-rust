//! `rustcode-base` — Layer 0: Core Foundation Utilities.
//!
//! Provides the core architectural building blocks mirroring VS Code's runtime model:
//! - Disposables (`Disposable`, `DisposableStore`)
//! - Typed Event Emitter (`Emitter`, `Event`)
//! - Cancellation Tokens (`CancellationTokenSource`, `CancellationToken`)
//! - VS Code `when` Clause Context Key Evaluator (`ContextKeyExpr`, `ContextKeyService`)
//! - Canonical VS Code language ID, extension, and filename detection (`55+` core languages)

pub mod cancellation;
pub mod context_key;
pub mod disposable;
pub mod event;

pub use cancellation::{CancellationToken, CancellationTokenSource};
pub use context_key::{ContextKeyError, ContextKeyExpr, ContextKeyService};
pub use disposable::{ActionDisposable, ArcDisposable, Disposable, DisposableStore, to_disposable};
pub use event::{Emitter, Event};

/// Maps a file extension (without leading dot, case-insensitive) to a distinct canonical
/// VS Code language ID, including distinct `javascriptreact`, `typescriptreact`, `jsonc`,
/// `scss`, and `less` IDs across 55+ core languages.
pub fn map_ext_to_lang_id_distinct(ext: &str) -> &'static str {
    let norm = ext.trim_start_matches('.');
    match norm.to_ascii_lowercase().as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" | "es6" | "pac" => "javascript",
        "jsx" => "javascriptreact",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "py" | "pyw" | "pyi" | "gyp" | "gypi" | "rpy" => "python",
        "go" => "go",
        "c" | "h" | "i" => "c",
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl"
        | "cu" | "cuh" => "cpp",
        "cs" | "csx" | "cake" => "csharp",
        "java" | "jav" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "rb" | "rbx" | "rjs" | "gemspec" | "rake" | "ru" | "erb" => "ruby",
        "php" | "php4" | "php5" | "phtml" | "ctp" => "php",
        "html" | "htm" | "shtml" | "xhtml" | "mdoc" | "jsp" | "asp" | "aspx" | "jshtm" => "html",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "json" | "har" | "ipynb" | "webmanifest" | "arb" => "json",
        "jsonc" | "code-workspace" | "code-snippets" => "jsonc",
        "yaml" | "yml" | "eyaml" | "eyml" | "cff" => "yaml",
        "toml" => "toml",
        "xml" | "xsd" | "xsl" | "xslt" | "svg" | "plist" | "csproj" | "fsproj" | "vbproj"
        | "props" | "targets" | "xaml" | "fxml" | "wsdl" | "rss" | "atom" | "dtd" | "xlf"
        | "xliff" | "nuspec" | "iml" => "xml",
        "md" | "markdown" | "mdown" | "mkd" | "mdwn" | "markdn" | "mdtxt" | "mdtext" | "mdx" => {
            "markdown"
        }
        "sql" | "dsql" | "ddl" | "dml" | "psql" => "sql",
        "sh" | "bash" | "zsh" | "ksh" | "csh" | "tcsh" | "fish" | "ebuild" | "bashrc"
        | "bash_profile" | "bash_aliases" | "zshrc" | "zprofile" | "zshenv" | "profile" => {
            "shellscript"
        }
        "ps1" | "psm1" | "psd1" | "pssc" | "psrc" => "powershell",
        "bat" | "cmd" => "bat",
        "dockerfile" | "containerfile" => "dockerfile",
        "mk" | "mak" | "make" => "makefile",
        "cmake" => "cmake",
        "lua" => "lua",
        "pl" | "pm" | "pod" | "t" | "psgi" => "perl",
        "r" | "rhistory" | "rprofile" | "rt" | "rmd" => "r",
        "dart" => "dart",
        "ex" | "exs" => "elixir",
        "erl" | "hrl" | "escript" => "erlang",
        "hs" | "lhs" | "hsc" => "haskell",
        "scala" | "sc" | "sbt" => "scala",
        "zig" | "zon" => "zig",
        "nix" => "nix",
        "proto" => "proto",
        "graphql" | "gql" => "graphql",
        "ini" | "cfg" | "conf" | "prefs" | "pro" | "editorconfig" => "ini",
        "properties" | "env" => "properties",
        "diff" | "patch" | "rej" => "diff",
        "tex" | "ltx" | "ctx" | "sty" | "cls" | "bib" => "latex",
        "hcl" | "tf" | "tfvars" | "nomad" => "hcl",
        "sol" => "solidity",
        "groovy" | "gvy" | "gradle" | "jenkinsfile" | "nf" => "groovy",
        "gitignore" | "dockerignore" | "npmignore" | "eslintignore" | "prettierignore"
        | "hgignore" | "gitattributes" | "gitmodules" => "ignore",
        "clj" | "cljs" | "cljc" | "cljx" | "clojure" | "edn" => "clojure",
        "fs" | "fsi" | "fsx" | "fsscript" => "fsharp",
        "ml" | "mli" => "ocaml",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "txt" | "text" | "log" | "" => "plaintext",
        _ => "plaintext",
    }
}

/// Maps a base filename (without directory path) to a canonical VS Code language ID
/// for extensionless, dotfile, and filename-pattern files (`Dockerfile`, `Makefile`,
/// `CMakeLists.txt`, `.gitignore`, `.env`, `Cargo.lock`, `Jenkinsfile`, etc.).
pub fn map_filename_to_lang_id(filename: &str) -> Option<&'static str> {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    if base.is_empty() {
        return None;
    }
    let lower = base.to_ascii_lowercase();

    // Exact filename matches (case-insensitive)
    match lower.as_str() {
        "dockerfile" | "containerfile" => return Some("dockerfile"),
        "makefile" | "gnumakefile" | "bsdmakefile" | "justfile" => return Some("makefile"),
        "cmakelists.txt" => return Some("cmake"),
        "cargo.lock" | "pipfile" | "poetry.lock" => return Some("toml"),
        "jenkinsfile" => return Some("groovy"),
        "vagrantfile" | "rakefile" | "gemfile" | "guardfile" | "podfile" | "fastfile"
        | "brewfile" => return Some("ruby"),
        "sconstruct" | "sconscript" => return Some("python"),
        "pkgbuild" | ".bashrc" | ".bash_profile" | ".bash_aliases" | ".bash_login"
        | ".bash_logout" | ".zshrc" | ".zprofile" | ".zshenv" | ".zlogin" | ".zlogout"
        | ".profile" | ".xprofile" => return Some("shellscript"),
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".dockerignore" | ".npmignore"
        | ".eslintignore" | ".prettierignore" | ".hgignore" | ".cvsignore" => {
            return Some("ignore");
        }
        ".env" => return Some("properties"),
        ".editorconfig" | ".gitconfig" | ".npmrc" | ".yarnrc" | ".pylintrc" => {
            return Some("ini");
        }
        "tsconfig.json" | "jsconfig.json" | "settings.json" | "keybindings.json"
        | "launch.json" | "tasks.json" | "extensions.json" | "devcontainer.json"
        | ".eslintrc.json" | ".babelrc" | ".eslintrc" | ".jshintrc" | ".bowerrc" => {
            return Some("jsonc");
        }
        "go.mod" | "go.sum" => return Some("go"),
        "rebar.config" => return Some("erlang"),
        _ => {}
    }

    // Prefix / glob-like filename conventions
    if lower.starts_with("dockerfile.") || lower.starts_with("containerfile.") {
        return Some("dockerfile");
    }
    if lower.starts_with("makefile.") {
        return Some("makefile");
    }
    if lower.starts_with("jenkinsfile.") {
        return Some("groovy");
    }
    if lower.starts_with(".env.") || lower.ends_with(".env") {
        return Some("properties");
    }

    None
}

/// Maps any file path or filename to a canonical distinct VS Code language ID,
/// checking filename rules first (`Dockerfile`, `Makefile`, `CMakeLists.txt`, `.gitignore`,
/// `.env`, `Cargo.lock`, `Jenkinsfile`, etc.) and falling back to distinct extension lookup.
pub fn map_path_to_lang_id(path: &str) -> &'static str {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    if let Some(lang) = map_filename_to_lang_id(base) {
        return lang;
    }
    if let Some((_, ext)) = base.rsplit_once('.') {
        if !base.starts_with('.') || base[1..].contains('.') {
            return map_ext_to_lang_id_distinct(ext);
        }
    }
    "plaintext"
}

/// Maps a file extension (without leading dot, case-insensitive) to a distinct canonical
/// VS Code language ID (`javascriptreact`, `typescriptreact`, `jsonc`, `scss`, `less`,
/// across all 58 core languages).
pub fn map_ext_to_lang_id(ext: &str) -> String {
    map_ext_to_lang_id_distinct(ext).to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        map_ext_to_lang_id, map_ext_to_lang_id_distinct, map_filename_to_lang_id,
        map_path_to_lang_id,
    };

    #[test]
    fn test_map_ext_to_lang_id_canonical() {
        assert_eq!(map_ext_to_lang_id("rs"), "rust");
        assert_eq!(map_ext_to_lang_id("RS"), "rust");
        assert_eq!(map_ext_to_lang_id("hh"), "cpp");
        assert_eq!(map_ext_to_lang_id("hxx"), "cpp");
        assert_eq!(map_ext_to_lang_id("hpp"), "cpp");
        assert_eq!(map_ext_to_lang_id("cc"), "cpp");
        assert_eq!(map_ext_to_lang_id("CPP"), "cpp");
        assert_eq!(map_ext_to_lang_id("txt"), "plaintext");
        assert_eq!(map_ext_to_lang_id("TXT"), "plaintext");
        assert_eq!(map_ext_to_lang_id("text"), "plaintext");
        assert_eq!(map_ext_to_lang_id("log"), "plaintext");
        assert_eq!(map_ext_to_lang_id(""), "plaintext");
        assert_eq!(map_ext_to_lang_id("sh"), "shellscript");
        assert_eq!(map_ext_to_lang_id("bash"), "shellscript");
        assert_eq!(map_ext_to_lang_id("xyz"), "plaintext");
        // Expanded core languages
        assert_eq!(map_ext_to_lang_id("cs"), "csharp");
        assert_eq!(map_ext_to_lang_id("java"), "java");
        assert_eq!(map_ext_to_lang_id("kt"), "kotlin");
        assert_eq!(map_ext_to_lang_id("swift"), "swift");
        assert_eq!(map_ext_to_lang_id("rb"), "ruby");
        assert_eq!(map_ext_to_lang_id("php"), "php");
        assert_eq!(map_ext_to_lang_id("xml"), "xml");
        assert_eq!(map_ext_to_lang_id("sql"), "sql");
        assert_eq!(map_ext_to_lang_id("ps1"), "powershell");
        assert_eq!(map_ext_to_lang_id("bat"), "bat");
        assert_eq!(map_ext_to_lang_id("lua"), "lua");
        assert_eq!(map_ext_to_lang_id("pl"), "perl");
        assert_eq!(map_ext_to_lang_id("r"), "r");
        assert_eq!(map_ext_to_lang_id("dart"), "dart");
        assert_eq!(map_ext_to_lang_id("ex"), "elixir");
        assert_eq!(map_ext_to_lang_id("erl"), "erlang");
        assert_eq!(map_ext_to_lang_id("hs"), "haskell");
        assert_eq!(map_ext_to_lang_id("scala"), "scala");
        assert_eq!(map_ext_to_lang_id("zig"), "zig");
        assert_eq!(map_ext_to_lang_id("nix"), "nix");
        assert_eq!(map_ext_to_lang_id("proto"), "proto");
        assert_eq!(map_ext_to_lang_id("graphql"), "graphql");
        assert_eq!(map_ext_to_lang_id("ini"), "ini");
        assert_eq!(map_ext_to_lang_id("properties"), "properties");
        assert_eq!(map_ext_to_lang_id("diff"), "diff");
        assert_eq!(map_ext_to_lang_id("tex"), "latex");
        assert_eq!(map_ext_to_lang_id("tf"), "hcl");
        assert_eq!(map_ext_to_lang_id("sol"), "solidity");
        assert_eq!(map_ext_to_lang_id("groovy"), "groovy");
        // Distinct VS Code IDs
        assert_eq!(map_ext_to_lang_id("jsx"), "javascriptreact");
        assert_eq!(map_ext_to_lang_id("tsx"), "typescriptreact");
        assert_eq!(map_ext_to_lang_id("jsonc"), "jsonc");
        assert_eq!(map_ext_to_lang_id("scss"), "scss");
        assert_eq!(map_ext_to_lang_id("less"), "less");
        assert_eq!(map_ext_to_lang_id("clj"), "clojure");
        assert_eq!(map_ext_to_lang_id("fs"), "fsharp");
        assert_eq!(map_ext_to_lang_id("ml"), "ocaml");
        assert_eq!(map_ext_to_lang_id("m"), "objective-c");
        assert_eq!(map_ext_to_lang_id("mm"), "objective-cpp");
        assert_eq!(map_ext_to_lang_id("gitignore"), "ignore");
    }

    #[test]
    fn test_distinct_ids_and_filename_detection() {
        assert_eq!(map_ext_to_lang_id_distinct("jsx"), "javascriptreact");
        assert_eq!(map_ext_to_lang_id_distinct("tsx"), "typescriptreact");
        assert_eq!(map_ext_to_lang_id_distinct("jsonc"), "jsonc");
        assert_eq!(map_ext_to_lang_id_distinct("scss"), "scss");
        assert_eq!(map_ext_to_lang_id_distinct("less"), "less");

        assert_eq!(map_filename_to_lang_id("Dockerfile"), Some("dockerfile"));
        assert_eq!(map_filename_to_lang_id("Dockerfile.prod"), Some("dockerfile"));
        assert_eq!(map_filename_to_lang_id("Makefile"), Some("makefile"));
        assert_eq!(map_filename_to_lang_id("GNUmakefile"), Some("makefile"));
        assert_eq!(map_filename_to_lang_id("CMakeLists.txt"), Some("cmake"));
        assert_eq!(map_filename_to_lang_id(".gitignore"), Some("ignore"));
        assert_eq!(map_filename_to_lang_id(".dockerignore"), Some("ignore"));
        assert_eq!(map_filename_to_lang_id(".env"), Some("properties"));
        assert_eq!(map_filename_to_lang_id(".env.local"), Some("properties"));
        assert_eq!(map_filename_to_lang_id("Cargo.lock"), Some("toml"));
        assert_eq!(map_filename_to_lang_id("Jenkinsfile"), Some("groovy"));
        assert_eq!(map_filename_to_lang_id("tsconfig.json"), Some("jsonc"));

        assert_eq!(map_path_to_lang_id("/repo/docker/Dockerfile.dev"), "dockerfile");
        assert_eq!(map_path_to_lang_id("C:\\proj\\src\\App.tsx"), "typescriptreact");
        assert_eq!(map_path_to_lang_id("src/styles/theme.scss"), "scss");
        assert_eq!(map_path_to_lang_id("src/styles/base.less"), "less");
        assert_eq!(map_path_to_lang_id(".vscode/settings.json"), "jsonc");
        assert_eq!(map_path_to_lang_id("infra/main.tf"), "hcl");
        assert_eq!(map_path_to_lang_id("contracts/Token.sol"), "solidity");
    }
}
