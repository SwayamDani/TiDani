//! Validation of model-written SQL. This is a security boundary: the text
//! comes from outside the node, and only what is proven harmless runs.
//!
//! Accepted: one `SELECT` (optionally with top-level, non-recursive `WITH`),
//! with subqueries, joins, grouping, window functions, `ORDER BY` and
//! `LIMIT`/`OFFSET`, over plain table names the caller may read, calling only
//! functions on [`ALLOWED_FUNCTIONS`]. Everything else is refused: DDL and
//! DML, several statements, `PRAGMA`/`ATTACH`/`COPY`/`INSTALL`/`LOAD`/`SET`/
//! `CALL`, set operations (as in the Python aligner's model path), table
//! functions and file paths as tables (`read_csv`, `'x.csv'`), qualified names
//! (`main.t`, `information_schema.tables`), `WITH` below the top level,
//! recursive CTEs, comments, placeholders, `SELECT INTO`, locking clauses,
//! sampling, `PIVOT`/`UNPIVOT`, lambdas.
//!
//! CTE scoping is exact: a CTE body sees only the CTEs defined before it; the
//! main query sees all. A name that is not a visible CTE must be a table the
//! caller may read, and an unreadable table is reported exactly like a
//! missing one, so the refusal is no existence oracle.
//!
//! Execution adds a second, independent check on DuckDB's own parse of the
//! rendered statement (see `exec`), so a disagreement between this parser
//! and DuckDB's cannot smuggle a table or function through.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FunctionArguments, LimitClause, ObjectName, ObjectNamePart, Query, Select, SelectFlavor, SetExpr, Statement,
    TableFactor, Value, Visit, Visitor,
};
use sqlparser::dialect::DuckDbDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};

/// Longest SQL text accepted.
pub const MAX_SQL_BYTES: usize = 16 << 10;

/// Functions a query may call (lower-case, unqualified). Nothing here reads
/// files, settings, variables, the catalog, or runs SQL.
pub const ALLOWED_FUNCTIONS: &[&str] = &[
    // aggregates
    "count",
    "count_star",
    "sum",
    "avg",
    "mean",
    "min",
    "max",
    "median",
    "mode",
    "stddev",
    "stddev_samp",
    "stddev_pop",
    "variance",
    "var_samp",
    "var_pop",
    "string_agg",
    "group_concat",
    "listagg",
    "first",
    "last",
    "any_value",
    "arg_max",
    "arg_min",
    "argmax",
    "argmin",
    "max_by",
    "min_by",
    "quantile",
    "quantile_cont",
    "quantile_disc",
    "percentile_cont",
    "percentile_disc",
    "approx_count_distinct",
    "approx_quantile",
    "bool_and",
    "bool_or",
    "count_if",
    "countif",
    "product",
    "corr",
    "covar_pop",
    "covar_samp",
    "regr_slope",
    "regr_intercept",
    "regr_r2",
    "entropy",
    "kurtosis",
    "skewness",
    "fsum",
    "sumkahan",
    "kahan_sum",
    "bit_and",
    "bit_or",
    "bit_xor",
    // window
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "cume_dist",
    "ntile",
    "lag",
    "lead",
    "first_value",
    "last_value",
    "nth_value",
    // numbers
    "abs",
    "round",
    "round_even",
    "roundbankers",
    "ceil",
    "ceiling",
    "floor",
    "trunc",
    "sign",
    "sqrt",
    "cbrt",
    "power",
    "pow",
    "exp",
    "ln",
    "log",
    "log10",
    "log2",
    "mod",
    "greatest",
    "least",
    "pi",
    "degrees",
    "radians",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "isnan",
    "isinf",
    "isfinite",
    "even",
    "gcd",
    "lcm",
    "divide",
    "add",
    "subtract",
    "multiply",
    "fdiv",
    "fmod",
    // null handling and conditionals
    "coalesce",
    "nullif",
    "ifnull",
    "if",
    "iif",
    // text
    "lower",
    "upper",
    "lcase",
    "ucase",
    "length",
    "char_length",
    "character_length",
    "strlen",
    "len",
    "trim",
    "ltrim",
    "rtrim",
    "substr",
    "substring",
    "replace",
    "concat",
    "concat_ws",
    "left",
    "right",
    "strpos",
    "instr",
    "position",
    "contains",
    "starts_with",
    "ends_with",
    "prefix",
    "suffix",
    "regexp_matches",
    "regexp_full_match",
    "regexp_replace",
    "regexp_extract",
    "lpad",
    "rpad",
    "reverse",
    "split_part",
    "repeat",
    "ascii",
    "chr",
    "printf",
    "format",
    "strip_accents",
    "levenshtein",
    "damerau_levenshtein",
    "jaro_winkler_similarity",
    "jaro_similarity",
    "jaccard",
    "hamming",
    "like_escape",
    "ilike_escape",
    "translate",
    "unicode",
    "ord",
    "nfc_normalize",
    // dates and times
    "date_part",
    "datepart",
    "date_trunc",
    "datetrunc",
    "date_diff",
    "datediff",
    "date_sub",
    "datesub",
    "date_add",
    "year",
    "month",
    "day",
    "quarter",
    "week",
    "weekofyear",
    "weekday",
    "dayofweek",
    "dayofmonth",
    "dayofyear",
    "isodow",
    "isoyear",
    "yearweek",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "epoch",
    "epoch_ms",
    "strftime",
    "strptime",
    "try_strptime",
    "make_date",
    "make_timestamp",
    "make_time",
    "last_day",
    "monthname",
    "dayname",
    "age",
    "current_date",
    "today",
    "now",
    "current_timestamp",
    "get_current_timestamp",
    "to_days",
    "to_months",
    "to_years",
    "to_hours",
    "to_minutes",
    "to_seconds",
    "to_weeks",
    "to_milliseconds",
    "to_microseconds",
    "time_bucket",
    "century",
    "decade",
    "millennium",
    "era",
    "extract",
    // types
    "typeof",
];

/// Is `name` a plain identifier: ASCII letters, digits and underscores only?
/// Every stored table name has this shape, so a table or CTE name outside it
/// is refused. That keeps this crate's lower-casing and DuckDB's case folding
/// in exact agreement (no Unicode folding such as the Kelvin sign to `k`), and
/// no name can look like a path for a replacement scan.
pub fn plain_identifier(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Is `name` (lower-case) an allowed function?
pub fn function_allowed(name: &str) -> bool {
    ALLOWED_FUNCTIONS.contains(&name)
}

/// Why a query was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Rejection(pub String);

fn reject<T>(msg: impl Into<String>) -> Result<T, Rejection> {
    Err(Rejection(msg.into()))
}

/// A query that passed validation.
#[derive(Debug, Clone)]
pub struct Validated {
    /// The parsed query (rendered again for execution, never the original text).
    pub query: Query,
    /// Tables it reads (lower-case), sorted.
    pub tables: BTreeSet<String>,
    /// CTE names it defines (lower-case).
    pub ctes: Vec<String>,
}

/// Validate `sql`; `readable(name)` says whether the caller may read table `name` (lower-case).
pub fn validate(sql: &str, readable: &dyn Fn(&str) -> bool) -> Result<Validated, Rejection> {
    if sql.len() > MAX_SQL_BYTES {
        return reject(format!("SQL is longer than {MAX_SQL_BYTES} bytes"));
    }
    if sql.contains('\0') {
        return reject("SQL contains a NUL byte");
    }
    let dialect = DuckDbDialect {};
    let tokens = Tokenizer::new(&dialect, sql).tokenize().map_err(|e| Rejection(format!("could not read SQL: {e}")))?;
    for t in &tokens {
        match t {
            Token::Whitespace(Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)) => {
                return reject("SQL comments are not permitted");
            }
            Token::Placeholder(_) => return reject("placeholders are not permitted"),
            _ => {}
        }
    }
    let mut stmts = Parser::parse_sql(&dialect, sql).map_err(|e| Rejection(format!("could not parse SQL: {e}")))?;
    if stmts.len() != 1 {
        return reject("only one SELECT statement is permitted");
    }
    let Some(Statement::Query(query)) = stmts.pop() else {
        return reject("only SELECT queries are permitted");
    };
    let query = *query;
    let mut ctes: Vec<String> = Vec::new();
    let mut tables = BTreeSet::new();
    if let Some(with) = &query.with {
        if with.recursive {
            return reject("recursive CTEs are not permitted");
        }
        for cte in &with.cte_tables {
            if cte.from.is_some() {
                return reject("CTE FROM clauses are not permitted");
            }
            if !plain_identifier(&cte.alias.name.value) || !matches!(cte.alias.name.quote_style, None | Some('"')) {
                return reject("CTE names must be letters, digits and underscores");
            }
            let name = cte.alias.name.value.to_ascii_lowercase();
            if ctes.contains(&name) {
                return reject(format!("CTE '{name}' is defined twice"));
            }
            // The body sees only the CTEs before it.
            check_query(&cte.query, &ctes, readable, false, &mut tables)?;
            ctes.push(name);
        }
    }
    let mut main = query.clone();
    main.with = None;
    check_query(&main, &ctes, readable, true, &mut tables)?;
    Ok(Validated { query, tables, ctes })
}

fn check_query(
    q: &Query,
    visible: &[String],
    readable: &dyn Fn(&str) -> bool,
    top: bool,
    tables: &mut BTreeSet<String>,
) -> Result<(), Rejection> {
    let mut v = Check { visible, readable, top_pending: top, tables, error: None };
    let _ = q.visit(&mut v);
    match v.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

struct Check<'a> {
    visible: &'a [String],
    readable: &'a dyn Fn(&str) -> bool,
    /// The next query visited is the (CTE-less) main query.
    top_pending: bool,
    tables: &'a mut BTreeSet<String>,
    error: Option<Rejection>,
}

impl Check<'_> {
    fn fail(&mut self, msg: impl Into<String>) -> ControlFlow<()> {
        self.error = Some(Rejection(msg.into()));
        ControlFlow::Break(())
    }
}

fn check_select(s: &Select) -> Result<(), &'static str> {
    if s.into.is_some() {
        return Err("SELECT INTO is not permitted");
    }
    if s.top.is_some() {
        return Err("TOP is not permitted; use LIMIT");
    }
    if !s.lateral_views.is_empty() || s.prewhere.is_some() || !s.connect_by.is_empty() {
        return Err("this SELECT clause is not permitted");
    }
    if !s.cluster_by.is_empty() || !s.distribute_by.is_empty() || !s.sort_by.is_empty() {
        return Err("this SELECT clause is not permitted");
    }
    if s.value_table_mode.is_some() || !s.optimizer_hints.is_empty() || s.select_modifiers.is_some() {
        return Err("this SELECT clause is not permitted");
    }
    if !matches!(s.flavor, SelectFlavor::Standard) {
        return Err("FROM-first SELECT is not permitted");
    }
    Ok(())
}

impl Visitor for Check<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        let top = std::mem::replace(&mut self.top_pending, false);
        if q.with.is_some() && !top {
            return self.fail("WITH is permitted only at the top of the query");
        }
        if !q.locks.is_empty() || q.for_clause.is_some() || q.settings.is_some() || q.format_clause.is_some() {
            return self.fail("this query clause is not permitted");
        }
        if !q.pipe_operators.is_empty() || q.fetch.is_some() {
            return self.fail("this query clause is not permitted");
        }
        match &q.limit_clause {
            None => {}
            Some(LimitClause::LimitOffset { limit_by, .. }) if limit_by.is_empty() => {}
            Some(_) => return self.fail("only LIMIT n [OFFSET m] is permitted"),
        }
        match q.body.as_ref() {
            SetExpr::Select(s) => {
                if let Err(e) = check_select(s) {
                    return self.fail(e);
                }
            }
            SetExpr::Query(_) => {}
            SetExpr::SetOperation { .. } => {
                return self.fail("only one SELECT is permitted: no UNION, INTERSECT or EXCEPT");
            }
            _ => return self.fail("only SELECT queries are permitted"),
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, t: &TableFactor) -> ControlFlow<()> {
        match t {
            TableFactor::Table {
                args,
                with_hints,
                version,
                with_ordinality,
                partitions,
                json_path,
                sample,
                index_directives,
                inheritance,
                ..
            } => {
                if args.is_some() {
                    return self.fail("table functions are not permitted");
                }
                if !with_hints.is_empty()
                    || version.is_some()
                    || *with_ordinality
                    || !partitions.is_empty()
                    || json_path.is_some()
                    || sample.is_some()
                    || !index_directives.is_empty()
                    || inheritance.is_some()
                {
                    return self.fail("table modifiers are not permitted");
                }
                ControlFlow::Continue(())
            }
            TableFactor::Derived { sample, .. } => {
                if sample.is_some() {
                    return self.fail("table modifiers are not permitted");
                }
                ControlFlow::Continue(())
            }
            TableFactor::NestedJoin { .. } => ControlFlow::Continue(()),
            _ => self.fail("only tables and subqueries are permitted in FROM"),
        }
    }

    fn pre_visit_relation(&mut self, name: &ObjectName) -> ControlFlow<()> {
        let [ObjectNamePart::Identifier(id)] = name.0.as_slice() else {
            return self.fail("qualified table names are not permitted");
        };
        if !matches!(id.quote_style, None | Some('"')) {
            return self.fail("table names must be plain identifiers");
        }
        let lower = id.value.to_ascii_lowercase();
        // A name outside the plain shape is no stored table and no CTE, so it
        // gets the same refusal as any missing table.
        let plain = plain_identifier(&id.value);
        if plain && self.visible.contains(&lower) {
            return ControlFlow::Continue(());
        }
        if plain && (self.readable)(&lower) {
            self.tables.insert(lower);
            return ControlFlow::Continue(());
        }
        let shown: String = id.value.chars().take(80).collect();
        self.fail(format!("unknown table '{shown}'"))
    }

    fn pre_visit_expr(&mut self, e: &Expr) -> ControlFlow<()> {
        match e {
            Expr::Function(f) => {
                let [ObjectNamePart::Identifier(id)] = f.name.0.as_slice() else {
                    return self.fail("qualified function names are not permitted");
                };
                let lower = id.value.to_ascii_lowercase();
                if id.quote_style.is_some() || !id.value.is_ascii() || !function_allowed(&lower) {
                    let shown: String = id.value.chars().take(60).collect();
                    return self.fail(format!("function '{shown}' is not permitted"));
                }
                if !matches!(f.parameters, FunctionArguments::None) {
                    return self.fail("function parameters are not permitted");
                }
                if matches!(f.args, FunctionArguments::Subquery(_)) {
                    return self.fail("a subquery as a function's argument is not permitted");
                }
                ControlFlow::Continue(())
            }
            Expr::Value(v) if matches!(v.value, Value::Placeholder(_)) => self.fail("placeholders are not permitted"),
            Expr::Lambda(_) => self.fail("lambda functions are not permitted"),
            _ => ControlFlow::Continue(()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn ok(sql: &str) -> Validated {
        validate(sql, &|t| t == "sales" || t == "staff").unwrap_or_else(|e| unreachable!("{sql}: {e}"))
    }

    fn no(sql: &str) -> String {
        match validate(sql, &|t| t == "sales" || t == "staff") {
            Ok(_) => unreachable!("accepted: {sql}"),
            Err(e) => e.0,
        }
    }

    #[test]
    fn accepts() {
        assert_eq!(
            ok("SELECT region, sum(revenue) FROM sales GROUP BY region ORDER BY 2 DESC LIMIT 3").tables.len(),
            1
        );
        ok("SELECT * FROM sales WHERE region ILIKE '%n%' AND units BETWEEN 1 AND 5");
        ok("SELECT s.region FROM sales s JOIN staff t ON s.region = t.department");
        ok("SELECT (SELECT max(units) FROM sales) AS m");
        ok("SELECT region FROM sales WHERE units > (SELECT avg(units) FROM sales)");
        ok("SELECT * FROM (SELECT region, units FROM sales) x WHERE EXISTS (SELECT 1 FROM staff)");
        let v = ok("WITH a AS (SELECT * FROM sales), b AS (SELECT * FROM a) SELECT count(*) FROM b");
        assert_eq!(v.ctes, ["a", "b"]);
        ok("SELECT extract(year FROM d), date_trunc('month', d), CAST(x AS INTEGER), TRY_CAST(y AS DATE) FROM sales");
        ok("SELECT region, row_number() OVER (PARTITION BY region ORDER BY units) FROM sales");
        ok("SELECT \"Region\", 'it''s; DROP TABLE x' FROM \"SALES\"");
        ok("SELECT count(*) FILTER (WHERE units > 3), CASE WHEN units > 1 THEN 'a' ELSE 'b' END FROM sales;");
        ok("SELECT * FROM sales WHERE region = '--not a comment' OR region = '/* nor this */'");
        ok("SELECT 1");
    }

    #[test]
    fn rejects_statements() {
        for sql in [
            "DROP TABLE sales",
            "DELETE FROM sales",
            "INSERT INTO sales SELECT * FROM sales",
            "UPDATE sales SET units = 0",
            "CREATE TABLE x AS SELECT 1",
            "ALTER TABLE sales ADD COLUMN x INT",
            "SELECT 1; DROP TABLE sales",
            "SELECT 1; SELECT 2",
            "COPY sales TO '/tmp/x.csv'",
            "COPY (SELECT 1) TO '/tmp/x.csv'",
            "ATTACH '/tmp/x.db' AS x",
            "DETACH x",
            "PRAGMA version",
            "SET memory_limit = '10GB'",
            "INSTALL httpfs",
            "LOAD httpfs",
            "CALL pragma_version()",
            "EXPORT DATABASE '/tmp/x'",
            "CREATE MACRO m() AS 1",
            "EXPLAIN SELECT 1",
            "SELECT * INTO x FROM sales",
            "",
        ] {
            no(sql);
        }
    }

    #[test]
    fn rejects_reads_beyond_the_tables() {
        for sql in [
            "SELECT * FROM read_csv('/etc/passwd')",
            "SELECT * FROM read_csv_auto('/etc/passwd')",
            "SELECT * FROM read_parquet('x.parquet')",
            "SELECT * FROM read_text('/etc/passwd')",
            "SELECT * FROM glob('/home/*')",
            "SELECT * FROM '/etc/passwd'",
            "SELECT * FROM \"/etc/passwd\"",
            "SELECT * FROM 'https://example.com/x.csv'",
            "SELECT * FROM main.sales",
            "SELECT * FROM memory.main.sales",
            "SELECT * FROM information_schema.tables",
            "SELECT * FROM duckdb_tables()",
            "SELECT * FROM duckdb_settings",
            "SELECT * FROM _tabular_files",
            "SELECT * FROM salaries",
            "SELECT * FROM query('SELECT 1')",
            "SELECT * FROM range(10)",
            "SELECT * FROM sales, LATERAL read_csv('/etc/passwd')",
            "SELECT current_setting('memory_limit')",
            "SELECT getenv('HOME')",
            "SELECT getvariable('x')",
            "SELECT read_blob('/etc/passwd')",
            "SELECT json_execute_serialized_sql('x')",
            "SELECT main.lower('x')",
            "SELECT \"lower\"('x')",
            "SELECT * FROM sales TABLESAMPLE 10%",
            "SELECT * FROM sales UNION SELECT * FROM staff",
            "SELECT * FROM sales WHERE region IN (SELECT name FROM secret_table)",
            "SELECT * FROM (SELECT * FROM secret_table) s",
            "SELECT (SELECT max(x) FROM secret_table)",
            "SELECT * FROM sales WHERE EXISTS (SELECT 1 FROM secret_table)",
            "SELECT * FROM sales JOIN secret_table USING (region)",
            "WITH RECURSIVE r AS (SELECT 1) SELECT * FROM r",
            "SELECT * FROM (WITH x AS (SELECT 1) SELECT * FROM x) y",
            "WITH a AS (SELECT * FROM b), b AS (SELECT * FROM sales) SELECT * FROM a",
            "WITH a AS (SELECT * FROM secret_table) SELECT * FROM a",
            "SELECT list_transform([1, 2], x -> x + 1)",
            "SELECT * FROM sales -- comment",
            "SELECT * FROM sales /* comment */",
            "SELECT * FROM sales WHERE units = ?",
            "SELECT * FROM sales WHERE units = $1",
            "SELECT * FROM sales FOR UPDATE",
            "PIVOT sales ON region USING sum(units)",
            "SELECT * FROM sales PIVOT (sum(units) FOR region IN ('a'))",
        ] {
            no(sql);
        }
    }

    #[test]
    fn rejects_holes_found_in_review() {
        for sql in [
            // Unicode case folding: U+212A KELVIN SIGN lower-cases to `k`.
            "SELECT * FROM \"\u{212A}\"",
            "SELECT * FROM \"s\u{0430}les\"",
            "WITH \"x.csv\" AS (SELECT 1) SELECT * FROM \"x.csv\"",
            "WITH \"\u{212A}\" AS (SELECT 1) SELECT * FROM \"\u{212A}\"",
            "SELECT \"\u{212A}urtosis\"(units) FROM sales",
            "SELECT \u{212A}urtosis(units) FROM sales",
            // Utility statements as subqueries, TABLE and FROM-first forms.
            "SELECT * FROM (DESCRIBE secret_table)",
            "SELECT * FROM (SUMMARIZE secret_table)",
            "SELECT * FROM (SHOW TABLES)",
            "SELECT * FROM sales WHERE units IN (TABLE secret_table)",
            "SELECT 1 IN (FROM secret_table)",
            "SELECT * FROM sales WHERE units IN (VALUES (1))",
            // Functions hidden in clauses other than the select list.
            "SELECT * REPLACE (getenv('HOME') AS region) FROM sales",
            "SELECT * FROM sales ORDER BY getenv('HOME')",
            "SELECT region FROM sales GROUP BY region HAVING max(getenv('HOME')) > ''",
            "SELECT * FROM sales LIMIT 1 OFFSET (SELECT count(*) FROM secret_table)",
            "SELECT * FROM sales s JOIN staff t ON t.department = (SELECT x FROM secret_table)",
            "SELECT * FROM sales WINDOW w AS (ORDER BY getenv('HOME'))",
            "SELECT * FROM sales, unnest([1, 2])",
            "SELECT * FROM sales POSITIONAL JOIN secret_table",
        ] {
            no(sql);
        }
    }

    #[test]
    fn forbidden_and_missing_tables_look_alike() {
        let missing = no("SELECT * FROM nothing_here");
        let forbidden = validate("SELECT * FROM salaries", &|t| t == "sales").unwrap_err().0;
        assert_eq!(missing.replace("nothing_here", "X"), forbidden.replace("salaries", "X"));
    }

    #[test]
    fn cte_shadowing_does_not_widen_access() {
        // A CTE body cannot see a later CTE, so the name falls through to the table check.
        let e = no("WITH a AS (SELECT * FROM secret_table), secret_table AS (SELECT 1) SELECT * FROM a");
        assert!(e.contains("unknown table"));
        // Shadowing a readable table with a CTE is harmless and accepted.
        let v = ok("WITH sales AS (SELECT 1 AS x) SELECT * FROM sales");
        assert!(v.tables.is_empty());
    }
}
