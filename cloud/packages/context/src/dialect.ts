// The SQL a node's tabular validator accepts (node/crates/tabular README, "SQL validation and
// execution"), as the model is told it. This is guidance for the model, not a check: the node's
// validator is the only judge of what runs (RFC 0001 §12: one validator, at the boundary), and
// the cloud never trusts a statement because it passed anything here.
//
// ALLOWED_FUNCTIONS is node/crates/tabular/src/sql/validate.rs ALLOWED_FUNCTIONS, in its order;
// test/tabular.test.ts reads the Rust source and fails when the two differ.

export const ALLOWED_FUNCTIONS: readonly string[] = [
  // aggregates
  "count", "count_star", "sum", "avg", "mean", "min", "max", "median", "mode", "stddev", "stddev_samp", "stddev_pop",
  "variance", "var_samp", "var_pop", "string_agg", "group_concat", "listagg", "first", "last", "any_value", "arg_max",
  "arg_min", "argmax", "argmin", "max_by", "min_by", "quantile", "quantile_cont", "quantile_disc", "percentile_cont",
  "percentile_disc", "approx_count_distinct", "approx_quantile", "bool_and", "bool_or", "count_if", "countif", "product",
  "corr", "covar_pop", "covar_samp", "regr_slope", "regr_intercept", "regr_r2", "entropy", "kurtosis", "skewness", "fsum",
  "sumkahan", "kahan_sum", "bit_and", "bit_or", "bit_xor",
  // window
  "row_number", "rank", "dense_rank", "percent_rank", "cume_dist", "ntile", "lag", "lead", "first_value", "last_value",
  "nth_value",
  // numbers
  "abs", "round", "round_even", "roundbankers", "ceil", "ceiling", "floor", "trunc", "sign", "sqrt", "cbrt", "power",
  "pow", "exp", "ln", "log", "log10", "log2", "mod", "greatest", "least", "pi", "degrees", "radians", "sin", "cos",
  "tan", "asin", "acos", "atan", "atan2", "isnan", "isinf", "isfinite", "even", "gcd", "lcm", "divide", "add",
  "subtract", "multiply", "fdiv", "fmod",
  // null handling and conditionals
  "coalesce", "nullif", "ifnull", "if", "iif",
  // text
  "lower", "upper", "lcase", "ucase", "length", "char_length", "character_length", "strlen", "len", "trim", "ltrim",
  "rtrim", "substr", "substring", "replace", "concat", "concat_ws", "left", "right", "strpos", "instr", "position",
  "contains", "starts_with", "ends_with", "prefix", "suffix", "regexp_matches", "regexp_full_match", "regexp_replace",
  "regexp_extract", "lpad", "rpad", "reverse", "split_part", "repeat", "ascii", "chr", "printf", "format",
  "strip_accents", "levenshtein", "damerau_levenshtein", "jaro_winkler_similarity", "jaro_similarity", "jaccard",
  "hamming", "like_escape", "ilike_escape", "translate", "unicode", "ord", "nfc_normalize",
  // dates and times
  "date_part", "datepart", "date_trunc", "datetrunc", "date_diff", "datediff", "date_sub", "datesub", "date_add",
  "year", "month", "day", "quarter", "week", "weekofyear", "weekday", "dayofweek", "dayofmonth", "dayofyear", "isodow",
  "isoyear", "yearweek", "hour", "minute", "second", "millisecond", "microsecond", "epoch", "epoch_ms", "strftime",
  "strptime", "try_strptime", "make_date", "make_timestamp", "make_time", "last_day", "monthname", "dayname", "age",
  "current_date", "today", "now", "current_timestamp", "get_current_timestamp", "to_days", "to_months", "to_years",
  "to_hours", "to_minutes", "to_seconds", "to_weeks", "to_milliseconds", "to_microseconds", "time_bucket", "century",
  "decade", "millennium", "era", "extract",
  // types
  "typeof",
];

/** The validator's rules, as the model is told them. */
export const DIALECT_RULES =
  "SQL rules (anything else is refused before it runs):\n" +
  "- DuckDB dialect. Exactly one statement: a SELECT, optionally with a top-level, non-recursive WITH. No semicolon is needed.\n" +
  "- No comments (no -- and no /* */), no placeholders, no UNION, INTERSECT or EXCEPT, no WITH below the top level.\n" +
  "- Read only the tables named in the <schema> blocks, by their exact table name, unqualified (never schema.table). " +
  "No table functions (read_csv, range, glob, query ...), no file paths or URLs, no PIVOT, UNPIVOT or TABLESAMPLE.\n" +
  "- Write column names exactly as the schema writes them, double quotes included where shown. Text values listed " +
  "in a schema are spelled exactly as stored. `_row` is the row number in the source sheet.\n" +
  "- CAST, CASE, LIKE, ILIKE, IN, BETWEEN, IS NULL and arithmetic are fine. Call only these functions, unqualified: " +
  `${ALLOWED_FUNCTIONS.join(", ")}. No lambdas.\n` +
  "- LIMIT only as LIMIT n or LIMIT n OFFSET m; no FETCH or TOP. Only the first rows of a result come back, so " +
  "compute totals, counts and rankings in SQL rather than listing rows.";
