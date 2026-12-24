//! The language registry: file name, extension and shebang to language, and
//! the grammar behind each language.

use std::path::Path;

/// A language the crate has a grammar for.
///
/// Whether the grammar is compiled in depends on the `lang-*` cargo features
/// ([`Language::is_available`]); detection works for every variant either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Language {
    /// Python (`.py`, `.pyi`).
    Python,
    /// JavaScript, including JSX (`.js`, `.mjs`, `.cjs`, `.jsx`).
    JavaScript,
    /// TypeScript (`.ts`, `.mts`, `.cts`).
    TypeScript,
    /// TypeScript with JSX (`.tsx`). A separate grammar from TypeScript.
    Tsx,
    /// Go.
    Go,
    /// Rust.
    Rust,
    /// Java.
    Java,
    /// C.
    C,
    /// C++.
    Cpp,
    /// C#.
    CSharp,
    /// Ruby.
    Ruby,
    /// PHP.
    Php,
    /// Kotlin.
    Kotlin,
    /// Swift.
    Swift,
    /// Scala.
    Scala,
    /// Bash and other POSIX-style shells.
    Bash,
    /// SQL (generic dialect grammar).
    Sql,
}

impl Language {
    /// Every language, in a fixed order.
    pub const ALL: [Language; 17] = [
        Language::Python,
        Language::JavaScript,
        Language::TypeScript,
        Language::Tsx,
        Language::Go,
        Language::Rust,
        Language::Java,
        Language::C,
        Language::Cpp,
        Language::CSharp,
        Language::Ruby,
        Language::Php,
        Language::Kotlin,
        Language::Swift,
        Language::Scala,
        Language::Bash,
        Language::Sql,
    ];

    /// Stable lower-case name, used in outcomes and the index.
    pub fn name(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::JavaScript => "javascript",
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
            Language::Go => "go",
            Language::Rust => "rust",
            Language::Java => "java",
            Language::C => "c",
            Language::Cpp => "cpp",
            Language::CSharp => "csharp",
            Language::Ruby => "ruby",
            Language::Php => "php",
            Language::Kotlin => "kotlin",
            Language::Swift => "swift",
            Language::Scala => "scala",
            Language::Bash => "bash",
            Language::Sql => "sql",
        }
    }

    /// Language from its [`Language::name`].
    pub fn from_name(name: &str) -> Option<Language> {
        Language::ALL.into_iter().find(|l| l.name() == name)
    }

    /// Language from a bare extension (no dot, case-insensitive). `h` is
    /// ambiguous between C and C++ and resolves to C here; [`detect`] looks at
    /// the content.
    pub fn from_extension(ext: &str) -> Option<Language> {
        let ext = ext.to_ascii_lowercase();
        Some(match ext.as_str() {
            "py" | "pyi" | "pyw" => Language::Python,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "ts" | "mts" | "cts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            "go" => Language::Go,
            "rs" => Language::Rust,
            "java" => Language::Java,
            "c" | "h" => Language::C,
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" => Language::Cpp,
            "cs" => Language::CSharp,
            "rb" | "rake" | "gemspec" | "ru" => Language::Ruby,
            "php" | "phtml" | "php5" | "php7" => Language::Php,
            "kt" | "kts" => Language::Kotlin,
            "swift" => Language::Swift,
            "scala" | "sc" | "sbt" => Language::Scala,
            "sh" | "bash" | "zsh" | "ksh" => Language::Bash,
            "sql" => Language::Sql,
            _ => return None,
        })
    }

    /// Language from a file name without looking at the extension alone:
    /// `Rakefile`, `Gemfile`, `.bashrc` and similar.
    pub fn from_file_name(name: &str) -> Option<Language> {
        match name {
            "Rakefile" | "Gemfile" | "Guardfile" | "Vagrantfile" | "Podfile" | "Brewfile" => Some(Language::Ruby),
            ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".profile" | ".zshrc" | ".zshenv"
            | ".zprofile" | "PKGBUILD" => Some(Language::Bash),
            _ => None,
        }
    }

    /// Language from the first line of a script (`#!/usr/bin/env python3`).
    pub fn from_shebang(text: &str) -> Option<Language> {
        let first = text.lines().next()?;
        let rest = first.strip_prefix("#!")?.trim();
        let mut words = rest.split_whitespace();
        let mut prog = words.next()?;
        if prog.ends_with("/env") || prog == "env" {
            // Skip env's own options and NAME=value assignments.
            prog = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
        }
        let base = prog.rsplit('/').next().unwrap_or(prog);
        let stem = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        Some(match stem {
            "python" | "pypy" => Language::Python,
            "node" | "nodejs" | "deno" | "bun" => Language::JavaScript,
            "ts-node" | "tsx" => Language::TypeScript,
            "ruby" | "jruby" => Language::Ruby,
            "php" => Language::Php,
            "bash" | "sh" | "zsh" | "ksh" | "dash" | "ash" => Language::Bash,
            "scala" => Language::Scala,
            "kotlin" => Language::Kotlin,
            "swift" => Language::Swift,
            _ => return None,
        })
    }

    /// Whether this build includes the grammar (the `lang-*` features).
    pub fn is_available(self) -> bool {
        self.grammar().is_some()
    }

    /// The tree-sitter grammar, when compiled in.
    #[allow(unreachable_code)]
    pub fn grammar(self) -> Option<tree_sitter::Language> {
        Some(match self {
            #[cfg(feature = "lang-python")]
            Language::Python => tree_sitter_python::LANGUAGE.into(),
            #[cfg(feature = "lang-javascript")]
            Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            #[cfg(feature = "lang-typescript")]
            Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            #[cfg(feature = "lang-typescript")]
            Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            #[cfg(feature = "lang-go")]
            Language::Go => tree_sitter_go::LANGUAGE.into(),
            #[cfg(feature = "lang-rust")]
            Language::Rust => tree_sitter_rust::LANGUAGE.into(),
            #[cfg(feature = "lang-java")]
            Language::Java => tree_sitter_java::LANGUAGE.into(),
            #[cfg(feature = "lang-c")]
            Language::C => tree_sitter_c::LANGUAGE.into(),
            #[cfg(feature = "lang-cpp")]
            Language::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            #[cfg(feature = "lang-csharp")]
            Language::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
            #[cfg(feature = "lang-ruby")]
            Language::Ruby => tree_sitter_ruby::LANGUAGE.into(),
            #[cfg(feature = "lang-php")]
            Language::Php => tree_sitter_php::LANGUAGE_PHP.into(),
            #[cfg(feature = "lang-kotlin")]
            Language::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
            #[cfg(feature = "lang-swift")]
            Language::Swift => tree_sitter_swift::LANGUAGE.into(),
            #[cfg(feature = "lang-scala")]
            Language::Scala => tree_sitter_scala::LANGUAGE.into(),
            #[cfg(feature = "lang-bash")]
            Language::Bash => tree_sitter_bash::LANGUAGE.into(),
            #[cfg(feature = "lang-sql")]
            Language::Sql => tree_sitter_sequel::LANGUAGE.into(),
            #[allow(unreachable_patterns)]
            _ => return None,
        })
    }

    /// The tag query for this language (see `queries/`).
    pub(crate) fn query_source(self) -> &'static str {
        match self {
            Language::Python => include_str!("../queries/python.scm"),
            Language::JavaScript => include_str!("../queries/javascript.scm"),
            Language::TypeScript | Language::Tsx => include_str!("../queries/typescript.scm"),
            Language::Go => include_str!("../queries/go.scm"),
            Language::Rust => include_str!("../queries/rust.scm"),
            Language::Java => include_str!("../queries/java.scm"),
            Language::C => include_str!("../queries/c.scm"),
            Language::Cpp => include_str!("../queries/cpp.scm"),
            Language::CSharp => include_str!("../queries/csharp.scm"),
            Language::Ruby => include_str!("../queries/ruby.scm"),
            Language::Php => include_str!("../queries/php.scm"),
            Language::Kotlin => include_str!("../queries/kotlin.scm"),
            Language::Swift => include_str!("../queries/swift.scm"),
            Language::Scala => include_str!("../queries/scala.scm"),
            Language::Bash => include_str!("../queries/bash.scm"),
            Language::Sql => include_str!("../queries/sql.scm"),
        }
    }
}

/// Decides the language of a file from its path and content: file name, then
/// extension (with a content check for `.h`), then shebang. `None` for an
/// unknown language.
pub fn detect(path: &Path, text: &str) -> Option<Language> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if let Some(l) = Language::from_file_name(name) {
        return Some(l);
    }
    let ext = path.extension().and_then(|e| e.to_str());
    if let Some(ext) = ext {
        if ext.eq_ignore_ascii_case("h") {
            return Some(if looks_like_cpp(text) { Language::Cpp } else { Language::C });
        }
        if let Some(l) = Language::from_extension(ext) {
            return Some(l);
        }
    }
    if ext.is_none() || ext.is_some_and(|e| e.is_empty()) {
        return Language::from_shebang(text);
    }
    None
}

/// Whether a `.h` file is C++: it uses `namespace`, `template <`, `class X`,
/// `::` or `public:` outside of comment-free C. A heuristic by design; C++
/// grammar parses plain C, so a wrong answer costs only symbol kinds.
fn looks_like_cpp(text: &str) -> bool {
    let head = &text.as_bytes()[..text.len().min(64 * 1024)];
    let head = String::from_utf8_lossy(head);
    head.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("namespace ")
            || t.starts_with("template <")
            || t.starts_with("template<")
            || t.starts_with("class ")
            || t.starts_with("using namespace")
            || t.starts_with("public:")
            || t.starts_with("private:")
            || t.starts_with("extern \"C++\"")
            || (t.contains("::") && !t.starts_with("//") && !t.starts_with('*'))
    })
}
