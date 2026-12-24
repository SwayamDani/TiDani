//! The node's log (RFC 0002 §10, "Log streaming"): structured events with two sinks and one
//! rule between them.
//!
//! Every event is a fixed message (a `&'static str`: nothing is interpolated into it) and
//! fields, each marked when it is written:
//!
//! - [`stream`]: safe to leave the device: counts, durations, enum states, model identity,
//!   version numbers.
//! - [`local`]: everything else: paths, file names, SQL, query and question text, error
//!   strings (they quote paths and statements), anything derived from content or names.
//!
//! Sinks:
//!
//! - **stderr**, which the agent appends to the owner-only `~/.swarm/logs/aligner.log`: the
//!   whole line, local fields included. Paths in it are in the form results use
//!   ([`crate::paths::wire_source`]) wherever the code has a root and a relative path
//!   ([`path`]).
//! - **the relay's [`LogBuffer`]**, the one the relay streams as `log_line` frames while the
//!   owner allows watching: the message and the stream fields only. A local field leaves
//!   nothing behind, not even its name.
//!
//! `tracing` events (the relay crate and the libraries under it log through `tracing`, which
//! used to go nowhere) are routed here by [`install`]: the message is the message and every
//! field is local, except the few numeric fields in [`STREAM_FIELDS`]. Only the relay crate's
//! own events (target `relay…`, whose messages are string literals; a test scans the source
//! for that) keep their message in the buffer: an event from any other crate becomes the
//! fixed line "event from a dependency" with the crate's name, since a dependency's message
//! may quote a URL or a path.

use std::fmt::{Debug, Display, Write as _};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use relay::logs::LogBuffer;

/// How serious an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Normal operation.
    Info,
    /// Something did not work and the node carries on.
    Warn,
    /// Something failed.
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// One field of an event: a name, a value, and whether it may leave the device.
#[derive(Debug, Clone)]
pub struct Field {
    name: &'static str,
    value: String,
    stream: bool,
}

/// A field that stays on this computer (written to stderr only).
pub fn local(name: &'static str, value: impl Display) -> Field {
    Field { name, value: value.to_string(), stream: false }
}

/// A field safe to stream: a count, a duration, an enum state, a version number. Never a name,
/// a path, a statement, a question or an error string.
pub fn stream(name: &'static str, value: impl Display) -> Field {
    Field { name, value: value.to_string(), stream: true }
}

/// The user's home directory, for [`path`].
pub fn home_dir() -> Option<std::path::PathBuf> {
    // The same resolved home as the relay handler's results (`paths::user_home`), so a path
    // is labelled alike in a log line and in an answer.
    crate::paths::user_home()
}

/// A local field for a file under a source root, in the form results use
/// (`<root label>/<path under the root>`), never absolute.
pub fn path(name: &'static str, root: &Path, rel_path: &str) -> Field {
    local(name, crate::paths::wire_source(root, rel_path, home_dir().as_deref()))
}

/// The most characters of a streamed value (a stream value is short by nature).
const MAX_STREAM_VALUE: usize = 64;

fn clean_stream_value(v: &str) -> String {
    v.chars().filter(|c| !c.is_control()).take(MAX_STREAM_VALUE).collect()
}

fn unix_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A log: the local sink and, optionally, the streamed buffer.
pub struct Logger {
    buffer: Option<Arc<LogBuffer>>,
    sink: Mutex<Box<dyn Write + Send>>,
}

impl std::fmt::Debug for Logger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logger").field("buffer", &self.buffer.is_some()).finish()
    }
}

impl Logger {
    /// A logger writing local lines to `sink` and stream lines to `buffer`.
    pub fn new(buffer: Option<Arc<LogBuffer>>, sink: Box<dyn Write + Send>) -> Logger {
        Logger { buffer, sink: Mutex::new(sink) }
    }

    /// A logger whose local sink is stderr.
    pub fn to_stderr(buffer: Option<Arc<LogBuffer>>) -> Logger {
        Logger::new(buffer, Box::new(std::io::stderr()))
    }

    /// Records one event. See the module documentation for what goes where.
    pub fn event(&self, level: Level, message: &'static str, fields: &[Field]) {
        self.emit(level, message, fields, message);
    }

    /// `local_message` goes to the local sink, `stream_message` to the buffer.
    fn emit(&self, level: Level, local_message: &str, fields: &[Field], stream_message: &str) {
        let mut local_line = format!("aligner: [{}] {local_message}", level.tag());
        for f in fields {
            if f.stream {
                let _ = write!(local_line, " {}={}", f.name, clean_stream_value(&f.value));
            } else {
                // Quoted and escaped: a value with a newline cannot start a line of its own.
                let _ = write!(local_line, " {}={:?}", f.name, f.value);
            }
        }
        {
            let mut sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(sink, "{local_line}");
        }
        if let Some(buffer) = &self.buffer {
            let mut line = format!("[{}] {stream_message}", level.tag());
            for f in fields.iter().filter(|f| f.stream) {
                let _ = write!(line, " {}={}", f.name, clean_stream_value(&f.value));
            }
            buffer.record(line, unix_now());
        }
    }

    /// Marks the point the node is ready, in both sinks.
    pub fn ready(&self) {
        if let Some(buffer) = &self.buffer {
            buffer.record_ready(unix_now());
        }
        let mut sink = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(sink, "aligner: [info] node is ready");
    }

    /// The `tracing` subscriber that feeds this logger.
    pub fn tracing(self: &Arc<Self>) -> TracingBridge {
        TracingBridge { logger: self.clone() }
    }
}

static GLOBAL: OnceLock<Arc<Logger>> = OnceLock::new();

/// The process's logger: stderr only until [`install`] gives it the buffer.
pub fn global() -> &'static Arc<Logger> {
    GLOBAL.get_or_init(|| Arc::new(Logger::to_stderr(None)))
}

/// Sets the process's logger (stderr and `buffer`) and makes it the `tracing` subscriber.
/// Call once, early; a second call keeps the first logger. Returns the logger in use.
pub fn install(buffer: Arc<LogBuffer>) -> &'static Arc<Logger> {
    let logger = Arc::new(Logger::to_stderr(Some(buffer)));
    let _ = GLOBAL.set(logger);
    let g = global();
    // Fails when a subscriber is already set (tests): that one stays.
    let _ = tracing::subscriber::set_global_default(g.tracing());
    g
}

/// Records one event in the process's logger.
pub fn event(level: Level, message: &'static str, fields: &[Field]) {
    global().event(level, message, fields);
}

/// Marks the point the node is ready to serve (`LogBuffer::record_ready` and a local line).
pub fn ready() {
    global().ready();
}

/// The `tracing` fields whose values may be streamed, each a number the relay crate computes
/// (never text): `count` (rule counts), `dropped` (results above the level that were
/// dropped), `failures` and `retry_in` (key-fetch retries, seconds), `version` (manifest
/// version), `rules` (rule count), `platform` and `workspace` (key counts), `code` (the exit
/// code of a revocation). `kind` is an enum's name (`Stats`, `Profile`), accepted only as a
/// short alphanumeric word. A field of any other name, or of one of these names but carrying
/// text, is local.
pub const STREAM_FIELDS: &[&str] =
    &["count", "dropped", "failures", "retry_in", "version", "rules", "platform", "workspace", "code", "kind"];

/// A `tracing` subscriber that writes into a [`Logger`].
pub struct TracingBridge {
    logger: Arc<Logger>,
}

#[derive(Default)]
struct Collect {
    message: String,
    fields: Vec<Field>,
}

impl Collect {
    fn numeric(&mut self, f: &tracing::field::Field, v: String) {
        self.fields.push(Field {
            name: f.name(),
            value: v,
            stream: STREAM_FIELDS.contains(&f.name()) && f.name() != "kind",
        });
    }
}

impl tracing::field::Visit for Collect {
    fn record_u64(&mut self, f: &tracing::field::Field, v: u64) {
        self.numeric(f, v.to_string());
    }
    fn record_i64(&mut self, f: &tracing::field::Field, v: i64) {
        self.numeric(f, v.to_string());
    }
    fn record_f64(&mut self, f: &tracing::field::Field, v: f64) {
        self.numeric(f, v.to_string());
    }
    fn record_bool(&mut self, f: &tracing::field::Field, v: bool) {
        self.numeric(f, v.to_string());
    }
    fn record_str(&mut self, f: &tracing::field::Field, v: &str) {
        if f.name() == "message" {
            self.message = v.to_string();
        } else {
            self.fields.push(Field { name: f.name(), value: v.to_string(), stream: false });
        }
    }
    fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn Debug) {
        let text = format!("{v:?}");
        if f.name() == "message" {
            self.message = text;
        } else {
            let word = f.name() == "kind"
                && !text.is_empty()
                && text.len() <= 16
                && text.chars().all(|c| c.is_ascii_alphanumeric());
            self.fields.push(Field { name: f.name(), value: text, stream: word });
        }
    }
}

impl tracing::Subscriber for TracingBridge {
    fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
        // Info and above; `tracing`'s levels order by verbosity.
        *m.level() <= tracing::Level::INFO
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut c = Collect::default();
        event.record(&mut c);
        let level = match *event.metadata().level() {
            tracing::Level::ERROR => Level::Error,
            tracing::Level::WARN => Level::Warn,
            _ => Level::Info,
        };
        let target = event.metadata().target();
        let krate = target.split("::").next().unwrap_or("");
        if krate == "relay" {
            self.logger.emit(level, &c.message, &c.fields, &c.message);
        } else {
            // A dependency's message may quote a URL or a path: it stays local, and the
            // buffer gets a fixed line naming the crate (a static module path).
            let mut fields = c.fields;
            fields.push(stream_static("source", krate));
            self.logger.emit(level, &c.message, &fields, "event from a dependency");
        }
    }
}

/// A stream field from a string that is static in the program (a crate name from a
/// `tracing` target), never from data.
fn stream_static(name: &'static str, value: &str) -> Field {
    Field { name, value: value.to_string(), stream: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay::logs::LogBuffer;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn rig() -> (Arc<Logger>, Arc<LogBuffer>, Capture) {
        let buffer = Arc::new(LogBuffer::default());
        let cap = Capture::default();
        (Arc::new(Logger::new(Some(buffer.clone()), Box::new(cap.clone()))), buffer, cap)
    }

    /// Every line the buffer holds and every `log_line` frame made of it, as text.
    fn streamed(buffer: &LogBuffer) -> String {
        let (lines, _) = buffer.since(0);
        lines.iter().map(|l| serde_json::to_string(l).unwrap()).collect::<Vec<_>>().join("\n")
    }

    const PATH: &str = "/home/someone/secret-plans-MARKER1/q3-budget.xlsx";
    const SQL: &str = "SELECT salary FROM t_MARKER2_payroll WHERE name = 'MARKER3'";
    const QUESTION: &str = "what does MARKER4 earn";

    #[test]
    fn local_fields_never_reach_the_buffer_or_the_frames() {
        let (log, buffer, cap) = rig();
        log.event(Level::Info, "file indexed", &[local("path", PATH), stream("chunks", 12), stream("ms", 340)]);
        log.event(
            Level::Warn,
            "statement refused",
            &[local("sql", SQL), local("error", format!("syntax error near {SQL}")), stream("kind", "rejected")],
        );
        log.event(Level::Error, "search failed", &[local("question", QUESTION), stream("results", 0)]);
        let out = streamed(&buffer);
        for marker in [
            "MARKER1",
            "MARKER2",
            "MARKER3",
            "MARKER4",
            PATH,
            SQL,
            QUESTION,
            "secret-plans",
            "payroll",
            "salary",
            "path=",
            "sql=",
            "question=",
            "error=",
        ] {
            assert!(!out.contains(marker), "{marker:?} reached the buffer:\n{out}");
        }
        assert!(out.contains("file indexed") && out.contains("chunks=12") && out.contains("ms=340"), "{out}");
        assert!(out.contains("kind=rejected") && out.contains("results=0"), "{out}");
        // The local sink has all of it.
        let local_out = cap.text();
        for needle in ["MARKER1", "MARKER2", "MARKER3", "MARKER4", "chunks=12", "file indexed"] {
            assert!(local_out.contains(needle), "{needle} missing locally:\n{local_out}");
        }
        // A newline in a local value cannot forge a line.
        log.event(Level::Info, "x", &[local("path", "a\nforged line")]);
        assert!(cap.text().lines().all(|l| l.starts_with("aligner: ")));
    }

    #[test]
    fn a_stream_value_is_one_short_line() {
        let (log, buffer, _) = rig();
        log.event(Level::Info, "m", &[stream("state", format!("a\nb{}", "z".repeat(200)))]);
        let (lines, _) = buffer.since(0);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].line.contains('\n') && lines[0].line.len() < 120);
    }

    #[test]
    fn tracing_events_are_local_except_a_few_numbers() {
        let (log, buffer, cap) = rig();
        tracing::subscriber::with_default(log.tracing(), || {
            tracing::warn!(target: "relay::client", error = %PATH, count = 3u64, "relay: something went wrong");
            tracing::error!(target: "relay::grants", error = %SQL, retry_in = 12u64, version = 7u64, "grants: key fetch failed");
            // A stream-listed name carrying text stays local.
            tracing::info!(target: "relay::classifications", count = %QUESTION, "relay: odd");
            // Not info or above: dropped.
            tracing::debug!(target: "relay::client", error = %PATH, "relay: debug");
        });
        let out = streamed(&buffer);
        for marker in ["MARKER1", "MARKER2", "MARKER3", "MARKER4", "secret-plans", "payroll", "error="] {
            assert!(!out.contains(marker), "{marker:?} reached the buffer:\n{out}");
        }
        assert!(out.contains("relay: something went wrong") && out.contains("count=3"), "{out}");
        assert!(out.contains("retry_in=12") && out.contains("version=7"), "{out}");
        let local_out = cap.text();
        assert!(
            local_out.contains("MARKER1") && local_out.contains("MARKER2") && local_out.contains("MARKER4"),
            "{local_out}"
        );
        assert!(!local_out.contains("relay: debug"));
    }

    #[test]
    fn a_dependencys_message_never_reaches_the_buffer() {
        let (log, buffer, cap) = rig();
        tracing::subscriber::with_default(log.tracing(), || {
            tracing::warn!(target: "hyper_util::client", url = "http://x/MARKER5", "connect to http://x/MARKER5 failed");
        });
        let out = streamed(&buffer);
        assert!(!out.contains("MARKER5") && !out.contains("connect to"), "{out}");
        assert!(out.contains("event from a dependency") && out.contains("source=hyper_util"), "{out}");
        assert!(cap.text().contains("MARKER5"));
    }

    #[test]
    fn a_path_field_is_in_wire_form() {
        let (log, _, cap) = rig();
        log.event(Level::Info, "indexed", &[path("file", Path::new("/data/projects/alpha"), "notes/a.md")]);
        let text = cap.text();
        assert!(text.contains("file=\"alpha/notes/a.md\""), "{text}");
        assert!(!text.contains("/data/projects"), "{text}");
    }

    #[test]
    fn ready_is_marked_in_the_buffer() {
        let (log, buffer, cap) = rig();
        log.ready();
        let out = streamed(&buffer);
        assert!(out.contains("\"phase\":\"ready\""), "{out}");
        assert!(cap.text().contains("node is ready"));
    }

    /// The relay crate's tracing messages keep their text in the buffer, so they must be
    /// literals: nothing is interpolated into a message, data goes in a field.
    #[test]
    fn tracing_messages_in_the_relay_crate_and_here_are_literals() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut checked = 0;
        for dir in [here.join("src"), here.join("../relay/src")] {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let p = entry.path();
                if p.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for (n, line) in text.lines().enumerate() {
                    let Some(at) = line.find("tracing::") else { continue };
                    if !["info!(", "warn!(", "error!(", "debug!(", "trace!("].iter().any(|m| line[at..].contains(m)) {
                        continue;
                    }
                    checked += 1;
                    // The string literals of the call: none may carry a format argument.
                    let mut rest = &line[at..];
                    while let Some(open) = rest.find('"') {
                        let tail = &rest[open + 1..];
                        let close = tail.find('"').unwrap_or(tail.len());
                        let literal = &tail[..close];
                        assert!(
                            !literal.contains('{'),
                            "{}:{}: a tracing message with an argument: {line}",
                            p.display(),
                            n + 1
                        );
                        rest = &tail[(close + 1).min(tail.len())..];
                    }
                }
            }
        }
        assert!(checked > 20, "the scan found only {checked} tracing calls");
    }
}
