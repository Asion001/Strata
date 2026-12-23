//! WebDAV `SEARCH` over the listings (`nodes`) of a user's mounts: the apps'
//! media tab (photos and videos by date) and their search. Also the `REPORT`
//! of the favorites, which is a search for them.
//!
//! Compiled to one query. Everything from the request is bound to it, never
//! part of its text. As in SQL, a comparison with what an item doesn't have
//! is neither true nor false.

use std::sync::LazyLock;

use axum::body::Body;
use chrono::{DateTime, Utc};
use sqlx::{Postgres, QueryBuilder};
use strata_nc_compat::search::{Field, Filter, Op, Search};

use super::dav::{MOUNT_IDS, media_type, target_path};
use crate::auth::User;
use crate::error::{ApiResult, bad};
use crate::state::AppState;

/// The most one answer lists.
const MOST: i64 = 50_000;

/// A row found.
#[derive(sqlx::FromRow)]
pub struct Found {
    pub id: i64,
    /// The mount it is on, or is.
    pub mount_id: i64,
    pub mounted: bool,
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    pub etag: Option<String>,
}

pub async fn parse(body: Body) -> ApiResult<Search> {
    let text = super::dav::text(body).await?;
    Search::parse(&text).map_err(|_| bad("the search is not valid, or not supported"))
}

/// The folder a search is in. (Some apps write it as it is, not encoded.)
pub fn scope(u: &User, href: &str) -> ApiResult<String> {
    let path = match href.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => href,
    };
    let path = if path.starts_with("/files/") {
        format!("/remote.php/dav{path}")
    } else {
        path.to_string()
    };
    Ok(target_path(&path, u)?.1)
}

pub async fn run(st: &AppState, u: &User, scope: &str, s: &Search) -> ApiResult<Vec<Found>> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT f.id, f.mount_id, f.mounted, f.path, f.name, f.is_dir, f.size, f.mtime, f.etag FROM (
           SELECT n.id, m.id AS mount_id, FALSE AS mounted, length(m.path) AS depth, n.name, n.is_dir, n.size, n.mtime, n.etag,
                  CASE WHEN m.path = '' THEN '' ELSE m.path || '/' END
                  || CASE WHEN n.parent = '' THEN '' ELSE n.parent || '/' END || n.name AS path
           FROM nodes n JOIN mounts m ON m.volume_id = n.volume_id WHERE m.owner_id = ",
    );
    q.push_bind(u.id);
    q.push(" UNION ALL SELECT m.id + ").push_bind(MOUNT_IDS);
    q.push(
        ", m.id, TRUE, length(m.path), m.name, TRUE, 0, m.created_at, NULL, m.path
           FROM mounts m WHERE m.path <> '' AND m.owner_id = ",
    )
    .push_bind(u.id);
    // Not what a mount hides, nor what is being written.
    q.push(") f WHERE NOT EXISTS (SELECT 1 FROM mounts x WHERE x.owner_id = ")
        .push_bind(u.id)
        .push(
            " AND length(x.path) > f.depth AND (f.path = x.path OR starts_with(f.path, x.path || '/')))
              AND ('/' || f.path) !~ ",
        )
        .push_bind(crate::conflicts::STAGED_PART);
    if !scope.is_empty() {
        q.push(" AND starts_with(f.path, ")
            .push_bind(format!("{scope}/"))
            .push(")");
    }
    if !s.deep {
        let start = if scope.is_empty() {
            1
        } else {
            scope.chars().count() as i32 + 2
        };
        q.push(" AND strpos(substr(f.path, ")
            .push_bind(start)
            .push("), '/') = 0");
    }
    if let Some(f) = &s.filter {
        q.push(" AND ");
        filter(&mut q, u, f)?;
    }
    q.push(" ORDER BY ");
    for (field, down) in &s.order {
        if let Some(c) = column(*field) {
            q.push(c).push(if *down { " DESC, " } else { ", " });
        }
    }
    // (The same order each time, for one that asks in parts.)
    q.push("f.path LIMIT ")
        .push_bind(s.limit.unwrap_or(MOST).min(MOST))
        .push(" OFFSET ")
        .push_bind(s.offset);
    // (Not for longer than an app waits.)
    let mut tx = st.db.begin().await?;
    sqlx::query("SET LOCAL statement_timeout = '30s'")
        .execute(&mut *tx)
        .await?;
    let l = q.build_query_as().fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(l)
}

/// What to sort by, and compare numbers and dates with. (Dates are told in
/// whole seconds, so they are compared so.)
fn column(f: Field) -> Option<&'static str> {
    match f {
        Field::Name => Some("f.name"),
        Field::Modified => Some("date_trunc('second', f.mtime)"),
        Field::Size => Some("f.size"),
        Field::Id => Some("f.id"),
        Field::Type => Some(ENDING),
        Field::Favorite | Field::Owner | Field::Unknown => None,
    }
}

/// A name's extension, which says its type.
const ENDING: &str = r"lower(coalesce(substring(f.name from '^.+\.([^.]*)$'), ''))";

fn filter(q: &mut QueryBuilder<Postgres>, u: &User, f: &Filter) -> ApiResult<()> {
    let (op, field, value) = match f {
        Filter::And(l) => return all(q, u, l, " AND "),
        Filter::Or(l) => return all(q, u, l, " OR "),
        Filter::Not(f) => {
            q.push("(NOT ");
            filter(q, u, f)?;
            q.push(")");
            return Ok(());
        }
        Filter::Folder => {
            q.push("f.is_dir");
            return Ok(());
        }
        Filter::Is(op, field, value) => (*op, *field, value.as_str()),
    };
    let sign = match op {
        Op::Eq => " = ",
        Op::Lt => " < ",
        Op::Lte => " <= ",
        Op::Gt => " > ",
        Op::Gte => " >= ",
        Op::Like => " ILIKE ",
    };
    let word = value.trim();
    match (field, op) {
        (Field::Name, _) => {
            // (A backslash is itself, not an escape.)
            let value = match op {
                Op::Like => value.replace('\\', r"\\"),
                _ => value.into(),
            };
            q.push("f.name").push(sign).push_bind(value);
        }
        (Field::Type, Op::Eq | Op::Like) => {
            // Which extensions have such a type; also all others, if files
            // of no known type do.
            let fits = |t: &str| match op {
                Op::Eq => t.eq_ignore_ascii_case(word),
                _ => like(word, t),
            };
            let others = fits("application/octet-stream");
            let known: Vec<&str> = TYPES
                .iter()
                .filter(|(_, t)| fits(t) != others)
                .map(|(e, _)| *e)
                .collect();
            q.push("(NOT f.is_dir AND ").push(ENDING);
            q.push(if others { " <> ALL(" } else { " = ANY(" })
                .push_bind(known)
                .push("))");
        }
        (Field::Owner, Op::Eq) => {
            q.push_bind(word == u.username);
        }
        (Field::Favorite, Op::Eq) => {
            q.push("(EXISTS (SELECT 1 FROM favorites s WHERE s.user_id = ")
                .push_bind(u.id)
                .push(
                    " AND ((NOT f.mounted AND s.node_id = f.id) OR (f.mounted AND s.mount_id = f.mount_id))) = ",
                )
                .push_bind(matches!(word, "1" | "true" | "yes"))
                .push(")");
        }
        (Field::Modified, op) if op != Op::Like => {
            let t = date(word).ok_or_else(|| bad("invalid date in the search"))?;
            q.push(column(field).unwrap_or_default())
                .push(sign)
                .push_bind(t);
        }
        (Field::Size | Field::Id, op) if op != Op::Like => {
            // (An id may come as `oc:id` has it, with the server's behind.)
            let digits = word.bytes().take_while(u8::is_ascii_digit).count();
            let n = match field {
                Field::Id => word[..digits].parse(),
                _ => word.parse::<i64>(),
            };
            let n: i64 = n.map_err(|_| bad("invalid number in the search"))?;
            q.push(column(field).unwrap_or_default())
                .push(sign)
                .push_bind(n);
        }
        _ => {
            q.push("NULL::boolean");
        }
    }
    Ok(())
}

fn all(q: &mut QueryBuilder<Postgres>, u: &User, l: &[Filter], with: &str) -> ApiResult<()> {
    q.push("(");
    for (i, f) in l.iter().enumerate() {
        if i > 0 {
            q.push(with);
        }
        filter(q, u, f)?;
    }
    q.push(")");
    Ok(())
}

/// Every extension of a known type, and that type.
static TYPES: LazyLock<Vec<(&str, String)>> = LazyLock::new(|| {
    let known = mime_guess::get_extensions("*", "*").unwrap_or_default();
    let mut l: Vec<&str> = known.iter().chain(&super::dav::RAW).copied().collect();
    l.sort_unstable();
    l.dedup();
    l.into_iter()
        .map(|e| (e, media_type(&format!("x.{e}"))))
        .filter(|(_, t)| t != "application/octet-stream")
        .collect()
});

/// SQL's LIKE, in any case, without escapes.
fn like(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match (p, t) {
            ([], _) => t.is_empty(),
            ([b'%', p @ ..], _) => (0..=t.len()).any(|i| go(p, &t[i..])),
            ([b'_', p @ ..], [_, t @ ..]) => go(p, t),
            ([a, p @ ..], [b, t @ ..]) => a.eq_ignore_ascii_case(b) && go(p, t),
            _ => false,
        }
    }
    // (Types are short; of a pattern's many `%` one after another counts.)
    let mut p = pattern.as_bytes().to_vec();
    p.dedup_by(|a, b| *a == b'%' && *b == b'%');
    p.iter().filter(|c| **c == b'%').count() <= 4 && go(&p, text.as_bytes())
}

/// A date as the apps write them: ISO 8601, seconds since 1970, or as in
/// `getlastmodified`.
pub fn date(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(n) = s.parse::<i64>() {
        // (Up to the year 9999.)
        let known = (-62_135_596_800..253_402_300_800).contains(&n);
        return known.then(|| DateTime::from_timestamp(n, 0))?;
    }
    DateTime::parse_from_rfc3339(s)
        .or_else(|_| DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .or_else(|_| DateTime::parse_from_rfc2822(s))
        .ok()
        .map(|t| t.to_utc())
}

/// The search for the favorites below `scope`.
pub fn favorites(select: strata_nc_compat::dav::PropFind) -> Search {
    Search {
        select,
        scope: String::new(),
        deep: true,
        filter: Some(Filter::Is(Op::Eq, Field::Favorite, "1".into())),
        order: Vec::new(),
        limit: None,
        offset: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn likes() {
        for (p, t, yes) in [
            ("image/%", "image/jpeg", true),
            ("IMAGE/%", "image/jpeg", true),
            ("image/%", "video/mp4", false),
            ("%/mp4", "video/mp4", true),
            ("%%%%%%%%", "x", true),
            ("%a%b%c%d%e%", "abcde", false),
            ("vide_/mp4", "video/mp4", true),
            ("video/mp", "video/mp4", false),
            ("", "", true),
        ] {
            assert_eq!(like(p, t), yes, "{p} {t}");
        }
    }

    #[test]
    fn dates() {
        let t = DateTime::from_timestamp(1_500_000_000, 0);
        for s in [
            "1500000000",
            "2017-07-14T02:40:00Z",
            "2017-07-14T04:40:00+02:00",
            "2017-07-14T04:40:00+0200",
            "Fri, 14 Jul 2017 02:40:00 GMT",
        ] {
            assert_eq!(date(s), t, "{s}");
        }
        assert_eq!(date("yesterday"), None);
        assert_eq!(date("9999999999999"), None);
        assert_eq!(date(&i64::MIN.to_string()), None);
    }
}
