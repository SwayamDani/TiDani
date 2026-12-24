//! Schema cards (RFC 0002 §8.2): what the cloud model sees of a table to
//! write SQL against it. Bounded and deterministic; values are shown only
//! where SQL needs them:
//!
//! - numbers and dates: the range (min, max), no individual values;
//! - text with at most `dictionary_max` distinct values: the full dictionary
//!   (the model needs `region = 'EMEA'` spelled as stored);
//! - other text: character-class shapes (`A-9999`, `Aa Aa`) and the distinct
//!   count, never the values;
//! - booleans: nothing beyond the type.
//!
//! Every value is cut to `max_value_chars`, the column list to
//! `max_columns`, and the rendered card to `max_bytes` (columns past the
//! budget are listed as omitted). Cards are built only for tables the
//! caller's level may read (§10).

use serde::Serialize;

use crate::store::{is_numeric_type, Store, TableInfo};

/// Card bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardOptions {
    /// Most columns described.
    pub max_columns: usize,
    /// Text columns with at most this many distinct values show them all.
    pub dictionary_max: usize,
    /// Longest value shown, in characters.
    pub max_value_chars: usize,
    /// Most text shapes shown per column.
    pub max_shapes: usize,
    /// Most warnings and notes shown, each.
    pub max_lines: usize,
    /// Size budget of one rendered card.
    pub max_bytes: usize,
}

impl Default for CardOptions {
    fn default() -> Self {
        CardOptions {
            max_columns: 40,
            dictionary_max: 12,
            max_value_chars: 32,
            max_shapes: 3,
            max_lines: 8,
            max_bytes: 4096,
        }
    }
}

/// What a card says about a column's values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum CardValues {
    /// Smallest and largest value.
    Range {
        /// Smallest.
        min: String,
        /// Largest.
        max: String,
    },
    /// Every distinct value.
    Dictionary {
        /// Values, sorted.
        values: Vec<String>,
    },
    /// Shapes of the values, and how many distinct values there are.
    Shapes {
        /// Most frequent shapes first.
        shapes: Vec<String>,
        /// Distinct values.
        distinct: u64,
    },
    /// Nothing to show (booleans, all-null columns, nested types).
    None,
}

/// One column on a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CardColumn {
    /// Name as it must be written in SQL (quoted when needed).
    pub sql: String,
    /// DuckDB type.
    pub sql_type: String,
    /// Header as written, when it differs from the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Unit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// NULLs in the column.
    pub nulls: u64,
    /// Values.
    pub values: CardValues,
}

/// A schema card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaCard {
    /// Table name to use in SQL.
    pub table: String,
    /// Source file, relative to its source root.
    pub source: String,
    /// Sheet.
    pub sheet: String,
    /// Title rows found above the table.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Rows.
    pub rows: u64,
    /// Columns (without `_row`).
    pub columns: Vec<CardColumn>,
    /// Columns left out by the bounds.
    pub omitted_columns: usize,
    /// Normalisation decisions that could change an answer.
    pub warnings: Vec<String>,
}

const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "default",
    "deferrable",
    "desc",
    "describe",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "grant",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lateral",
    "leading",
    "limit",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "pivot",
    "placing",
    "primary",
    "qualify",
    "references",
    "returning",
    "select",
    "show",
    "some",
    "summarize",
    "symmetric",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "unpivot",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
];

/// An identifier as it must be written in SQL.
pub fn sql_ident(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !RESERVED.contains(&name);
    if plain {
        name.to_string()
    } else {
        crate::store::quote_ident(name)
    }
}

fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// The card for one table.
pub fn card(t: &TableInfo, o: &CardOptions) -> SchemaCard {
    let mut columns = Vec::new();
    for c in t.columns.iter().take(o.max_columns) {
        let st = &c.stats;
        let text = c.sql_type == "VARCHAR";
        let values = if text {
            match &st.dictionary {
                Some(d) if !d.is_empty() && d.len() <= o.dictionary_max => {
                    CardValues::Dictionary { values: d.iter().map(|v| cut(v, o.max_value_chars)).collect() }
                }
                _ if st.non_null > 0 => CardValues::Shapes {
                    shapes: st.shapes.iter().take(o.max_shapes).map(|(s, _)| cut(s, o.max_value_chars)).collect(),
                    distinct: st.distinct,
                },
                _ => CardValues::None,
            }
        } else {
            match (&st.min, &st.max) {
                (Some(a), Some(b)) => {
                    CardValues::Range { min: cut(a, o.max_value_chars), max: cut(b, o.max_value_chars) }
                }
                _ => CardValues::None,
            }
        };
        let header = (!c.display.is_empty() && c.display != c.name).then(|| cut(&c.display, o.max_value_chars * 2));
        columns.push(CardColumn {
            sql: sql_ident(&c.name),
            sql_type: c.sql_type.clone(),
            header,
            unit: c.unit.clone(),
            nulls: t.row_count.saturating_sub(st.non_null),
            values,
        });
    }
    let mut warnings: Vec<String> = t.warnings.iter().take(o.max_lines).map(|w| cut(w, 240)).collect();
    if t.warnings.len() > o.max_lines {
        warnings.push(format!("and {} more", t.warnings.len() - o.max_lines));
    }
    let mut card = SchemaCard {
        table: t.table.clone(),
        source: t.rel_path.clone(),
        sheet: t.sheet.clone(),
        title: t.title.as_deref().map(|s| cut(s, 120)),
        rows: t.row_count,
        omitted_columns: t.columns.len().saturating_sub(columns.len()),
        columns,
        warnings,
    };
    // Enforce the byte budget by dropping trailing columns.
    while card.render().len() > o.max_bytes && !card.columns.is_empty() {
        card.columns.pop();
        card.omitted_columns += 1;
    }
    card
}

impl SchemaCard {
    /// Compact text form, stable for the same table and options.
    pub fn render(&self) -> String {
        let mut s = format!("table {} -- {}", self.table, self.source);
        if !self.sheet.is_empty() {
            s.push_str(&format!(", sheet '{}'", self.sheet));
        }
        s.push_str(&format!(", {} rows\n", self.rows));
        if let Some(t) = &self.title {
            s.push_str(&format!("title: {t}\n"));
        }
        for c in &self.columns {
            s.push_str(&format!("  {} {}", c.sql, c.sql_type));
            if let Some(h) = &c.header {
                s.push_str(&format!(" header '{h}'"));
            }
            if let Some(u) = &c.unit {
                s.push_str(&format!(" unit '{u}'"));
            }
            match &c.values {
                CardValues::Range { min, max } => s.push_str(&format!(" range {min} .. {max}")),
                CardValues::Dictionary { values } => {
                    let v: Vec<String> = values.iter().map(|v| format!("'{}'", v.replace('\'', "''"))).collect();
                    s.push_str(&format!(" values {}", v.join(", ")));
                }
                CardValues::Shapes { shapes, distinct } => {
                    s.push_str(&format!(" {distinct} distinct, shaped {}", shapes.join(" | ")));
                }
                CardValues::None => {}
            }
            if c.nulls > 0 {
                s.push_str(&format!(" ({} null)", c.nulls));
            }
            s.push('\n');
        }
        s.push_str("  _row INTEGER source row number\n");
        if self.omitted_columns > 0 {
            s.push_str(&format!("  ({} more columns omitted)\n", self.omitted_columns));
        }
        for w in &self.warnings {
            s.push_str(&format!("warning: {w}\n"));
        }
        s
    }
}

impl Store {
    /// Cards for `tables` (names), skipping any the caller's level cannot read; sorted by table name.
    pub fn schema_cards(&self, tables: &[&str], max_level: i64, o: &CardOptions) -> crate::Result<Vec<SchemaCard>> {
        let mut out = Vec::new();
        for t in self.tables(max_level)? {
            if tables.iter().any(|n| n.eq_ignore_ascii_case(&t.table)) {
                out.push(card(&t, o));
            }
        }
        Ok(out)
    }

    /// Cards for every table of one file the caller may read.
    pub fn file_cards(
        &self,
        source_id: i64,
        rel_path: &str,
        max_level: i64,
        o: &CardOptions,
    ) -> crate::Result<Vec<SchemaCard>> {
        Ok(self
            .tables(max_level)?
            .iter()
            .filter(|t| t.source_id == source_id && t.rel_path == rel_path)
            .map(|t| card(t, o))
            .collect())
    }
}

/// Is a column numeric (for callers building summaries)?
pub fn numeric(c: &CardColumn) -> bool {
    is_numeric_type(&c.sql_type)
}
