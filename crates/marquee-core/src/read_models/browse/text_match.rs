//! Portable SQL `LIKE`, flexible text matching, and browse missing/scrubber expressions.
//!
//! Owns `escape_like_contains`, `flexible_like_pattern`, `compact_search_needle`,
//! `sql_flexible_text_match`, `sql_is_missing_expr`, and `sql_sort_title_initial_expr`.
//! Does *not* resolve `BrowseSqlFilters` (`browse::filters`) or execute queries.
//! Invariants: caps search length (256) and `%` wildcards (10) to prevent LIKE backtracking DoS;
//! separator-only needles fall back to literal escaped LIKE instead of match-all `"%"`.

use marquee_db::entities::{media_items, version_targets};
use marquee_domain::MediaType;
use sea_orm::sea_query::{Alias, Expr, Func, LikeExpr, SimpleExpr};

const MAX_FLEX_SEARCH_CHARS: usize = 256;
const MAX_FLEX_TOKENS: usize = 10;

/// Escapes SQL LIKE wildcards (`\`, `%`, `_`) and strips NUL bytes, wrapped in `%...%`.
pub(in crate::read_models) fn escape_like_contains(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    for ch in needle.chars().take(MAX_FLEX_SEARCH_CHARS) {
        match ch {
            '\0' => {}
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

fn is_title_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '-' | ':' | '.' | '\'' | '’' | '_')
}

/// Builds a bounded token-wildcard LIKE pattern where runs of whitespace or common title
/// separators become `%` (capped at `MAX_FLEX_TOKENS` tokens to prevent LIKE backtracking DoS).
/// Returns `None` for separator-only inputs so callers never emit a match-all `"%"` pattern.
pub(in crate::read_models) fn flexible_like_pattern(needle: &str) -> Option<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in needle.chars().take(MAX_FLEX_SEARCH_CHARS) {
        if ch == '\0' {
            continue;
        }
        if is_title_separator(ch) {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if matches!(ch, '\\' | '%') {
            current.push('\\');
            current.push(ch);
        } else {
            for lc in ch.to_lowercase() {
                current.push(lc);
            }
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return None;
    }
    if tokens.len() > MAX_FLEX_TOKENS {
        tokens.truncate(MAX_FLEX_TOKENS);
    }
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    for token in tokens {
        out.push_str(&token);
        out.push('%');
    }
    Some(out)
}

/// Strips whitespace and common separators so `"super kitties"` and `"superkitties"` both
/// normalize to `"superkitties"`.
pub(in crate::read_models) fn compact_search_needle(needle: &str) -> String {
    needle
        .chars()
        .take(MAX_FLEX_SEARCH_CHARS)
        .filter(|c| *c != '\0' && !is_title_separator(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Dual SQLite + PostgreSQL flexible LIKE match on a text column:
/// matches either the bounded token-wildcard pattern (`%super%kitties%`) OR the
/// separator-stripped column against the compact needle (`%superkitties%`).
pub(in crate::read_models) fn sql_flexible_text_match(
    col_expr: SimpleExpr,
    needle: &str,
) -> SimpleExpr {
    use sea_orm::sea_query::ExprTrait as _;
    let lower_col: SimpleExpr = Func::lower(col_expr).into();
    let Some(token_pattern) = flexible_like_pattern(needle) else {
        // Separator-only query: match literally (never emit match-all "%").
        let literal = escape_like_contains(&needle.to_lowercase());
        return Expr::expr(lower_col).like(LikeExpr::new(literal).escape('\\'));
    };
    let compact = compact_search_needle(needle);

    let token_match =
        Expr::expr(lower_col.clone()).like(LikeExpr::new(token_pattern).escape('\\'));

    if compact.is_empty() {
        return token_match;
    }

    let compact_pattern = escape_like_contains(&compact);
    let mut stripped = lower_col;
    for sep in [" ", "-", ":", ".", "'", "\u{2019}", "_"] {
        stripped = Func::cust(Alias::new("REPLACE"))
            .arg(stripped)
            .arg(sep)
            .arg("")
            .into();
    }
    let compact_match = Expr::expr(stripped).like(LikeExpr::new(compact_pattern).escape('\\'));

    token_match.or(compact_match)
}

/// Missing-target SQL predicate aligned with `dashboard.rs` and `wanted.rs`:
/// monitored targets with missing monitored episodes OR monitored movie targets with zero files.
pub(super) fn sql_is_missing_expr() -> SimpleExpr {
    use sea_orm::sea_query::ExprTrait as _;
    Expr::col((version_targets::Entity, version_targets::Column::Monitored))
        .eq(true)
        .and(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::MissingMonitoredCount,
            ))
            .gt(0)
            .or(
                Expr::col((media_items::Entity, media_items::Column::MediaType))
                    .eq(MediaType::Movie.as_str())
                    .and(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .eq(0),
                    ),
            ),
        )
}

/// Dual SQLite + PostgreSQL first-character expression matching `SELECT`/`GROUP BY` ASTs on PG.
pub(super) fn sql_sort_title_initial_expr() -> SimpleExpr {
    // Use SQL integer literals (`Expr::cust("1")`) rather than bind parameters (`Expr::val(1)`)
    // so PostgreSQL sees identical ASTs in `SELECT` and `GROUP BY` instead of `$1, $2` vs `$3, $4`.
    let trimmed = Func::cust(Alias::new("TRIM")).arg(Expr::col((
        media_items::Entity,
        media_items::Column::SortTitle,
    )));
    let first = Func::cust(Alias::new("SUBSTR"))
        .arg(trimmed)
        .arg(Expr::cust("1"))
        .arg(Expr::cust("1"));
    Func::upper(first).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::Query;
    use sea_orm::sea_query::PostgresQueryBuilder;

    #[test]
    fn scrubber_group_by_matches_select_expression_on_postgres() {
        let initial_expr = sql_sort_title_initial_expr();
        let mut stmt = Query::select();
        {
            use sea_orm::sea_query::ExprTrait as _;
            stmt.from(version_targets::Entity)
                .inner_join(
                    media_items::Entity,
                    Expr::col((media_items::Entity, media_items::Column::Id))
                        .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
                )
                .expr_as(initial_expr.clone(), Alias::new("initial"))
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Id))
                        .count()
                        .cast_as(Alias::new("BIGINT")),
                    Alias::new("cnt"),
                )
                .add_group_by([initial_expr]);
        }
        let (sql, values) = stmt.build(PostgresQueryBuilder);
        assert!(
            values.0.is_empty(),
            "scrubber SELECT/GROUP BY must not introduce positional bind params: {sql}"
        );
        let expected = r#"UPPER(SUBSTR(TRIM("media_items"."sort_title"), 1, 1))"#;
        assert!(
            sql.contains(&format!(r#"SELECT {expected} AS "initial""#)),
            "unexpected SELECT SQL: {sql}"
        );
        assert!(
            sql.ends_with(&format!("GROUP BY {expected}")),
            "GROUP BY must match SELECT expression identically for PostgreSQL: {sql}"
        );
    }

    #[test]
    fn escape_like_contains_strips_nul_and_escapes_wildcards() {
        assert_eq!(escape_like_contains("100%_\\x\0"), "%100\\%\\_\\\\x%");
    }

    #[test]
    fn flexible_like_pattern_caps_tokens_and_rejects_separator_only_match_all() {
        assert_eq!(
            flexible_like_pattern("super kitties").as_deref(),
            Some("%super%kitties%")
        );
        assert_eq!(
            flexible_like_pattern("Spider-Man: Home").as_deref(),
            Some("%spider%man%home%")
        );
        assert_eq!(flexible_like_pattern("---"), None);
        assert_eq!(flexible_like_pattern("..."), None);
        assert_eq!(flexible_like_pattern("   "), None);

        let many = (0..50).map(|_| "a").collect::<Vec<_>>().join(" ");
        let pat = flexible_like_pattern(&many).unwrap();
        assert_eq!(pat.matches('%').count(), MAX_FLEX_TOKENS + 1);

        assert_eq!(compact_search_needle("super kitties"), "superkitties");
        assert_eq!(compact_search_needle("Spider-Man: Home"), "spidermanhome");
    }

    #[test]
    fn sql_is_missing_expr_only_treats_zero_file_movies_as_missing() {
        let mut stmt = Query::select();
        stmt.from(version_targets::Entity)
            .expr(sql_is_missing_expr());
        let (sql, _) = stmt.build(PostgresQueryBuilder);
        assert!(sql.contains("media_type"), "expected media_type check: {sql}");
        assert!(
            !sql.contains("monitored_episode_count"),
            "must not flag series with 0 monitored episodes as missing: {sql}"
        );
    }
}
