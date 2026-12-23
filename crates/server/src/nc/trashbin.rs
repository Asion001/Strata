//! The trash as the apps know it: `/remote.php/dav/trashbin/<user>/trash`
//! lists it, a DELETE there is for good, a MOVE to `…/restore` puts an item
//! back. All of it is `trash`'s.
//!
//! An item is named as Nextcloud does, "<name>.d<number>", but with its
//! trash id, so that no two are alike. What is in a deleted folder isn't
//! shown.

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use percent_encoding::percent_decode_str;
use strata_nc_compat::dav::{self, DAV, NC, OC, Prop, Value, http_date};

use super::dav::{PART, asked, media_type, multistatus, not_allowed, options};
use crate::auth::User;
use crate::conflicts;
use crate::error::{ApiError, ApiResult, bad};
use crate::state::AppState;
use crate::trash::{self, Item};

/// Ids of items in the trash (which aren't files' any more).
const IDS: i64 = 3_000_000_000_000;

/// Where an address below `/remote.php/dav/trashbin/` points.
enum At {
    Trash,
    /// The item with this id, and the whole name it was asked by.
    Item(i64, String),
    Restore,
}

fn at(rest: &str, u: &User) -> ApiResult<At> {
    let rest = percent_decode_str(rest)
        .decode_utf8()
        .map_err(|_| bad("the path is not UTF-8"))?;
    let mut rest = rest.trim_end_matches('/').splitn(3, '/');
    // (Their own only, as with files.)
    if rest.next() != Some(&u.username) {
        return Err(ApiError::NotFound);
    }
    match (rest.next(), rest.next()) {
        (Some("trash"), None) => Ok(At::Trash),
        (Some("trash"), Some(name)) => {
            let id = name.rsplit_once(".d").and_then(|(_, id)| id.parse().ok());
            Ok(At::Item(id.ok_or(ApiError::NotFound)?, name.into()))
        }
        // (The name given there says nothing: it goes back where it was.)
        (Some("restore"), _) => Ok(At::Restore),
        _ => Err(ApiError::NotFound),
    }
}

fn name_of(i: &Item) -> String {
    format!("{}.d{}", i.name, i.id)
}

/// A request below `/remote.php/dav/trashbin/` (`rest`).
pub async fn answer(
    st: &AppState,
    u: &User,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let at = at(rest, u)?;
    let (st, user) = (st.clone(), u.id);
    match (method.as_str(), at) {
        ("OPTIONS", _) => Ok(options()),
        ("PROPFIND", At::Trash) => {
            let (ask, children) = asked(headers, body).await?;
            let items = if children {
                trash::items(&st, user).await?
            } else {
                Vec::new()
            };
            let base = base(u);
            let mut start = dav::start();
            let trash: [Prop; 3] = [
                (DAV, "displayname", "trash".into()),
                (DAV, "resourcetype", Value::Collection),
                (OC, "permissions", "GD".into()),
            ];
            dav::response(&mut start, &base, &ask, &trash);
            let part = move |l: Vec<Item>| {
                let mut out = String::new();
                l.iter().for_each(|i| add(&mut out, &st, &base, &ask, i));
                out
            };
            Ok(multistatus(futures::stream::iter([start]).chain(
                futures::stream::iter(items).chunks(PART).map(part),
            )))
        }
        ("PROPFIND", At::Item(id, name)) => {
            let (ask, _) = asked(headers, body).await?;
            let i = item(&st, user, id, &name).await?;
            let mut out = dav::start();
            add(&mut out, &st, &base(u), &ask, &i);
            Ok(multistatus(futures::stream::iter([out])))
        }
        ("DELETE", At::Trash) => {
            let done = conflicts::detached(async move { trash::empty_all(&st, user).await });
            match done.await? {
                (_, 0) => Ok(StatusCode::NO_CONTENT.into_response()),
                (_, n) => Err(ApiError::Unavailable(format!(
                    "{n} item(s) could not be deleted now; try again later"
                ))),
            }
        }
        ("DELETE", At::Item(id, name)) => {
            item(&st, user, id, &name).await?;
            conflicts::detached(async move { trash::purge(&st, id).await }).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        ("MOVE", At::Item(id, name)) => {
            restores(headers, u)?;
            item(&st, user, id, &name).await?;
            conflicts::detached(async move { trash::restore(&st, user, id).await }).await?;
            Ok(StatusCode::CREATED.into_response())
        }
        _ => Ok(not_allowed()),
    }
}

/// Refuse a MOVE to anywhere but `restore`.
fn restores(headers: &HeaderMap, u: &User) -> ApiResult<()> {
    // (Its last part may not be encoded, and isn't looked at.)
    let to = headers.get("destination").map(|d| d.as_bytes());
    let to = String::from_utf8_lossy(to.ok_or_else(|| bad("the Destination header is missing"))?);
    let path = match to.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => &to,
    };
    let mut to = path
        .strip_prefix("/remote.php/dav/trashbin/")
        .unwrap_or_default()
        .splitn(3, '/');
    let folder = [to.next(), to.next()].map(Option::unwrap_or_default);
    match at(&folder.join("/"), u) {
        Ok(At::Restore) => Ok(()),
        _ => Err(ApiError::Forbidden),
    }
}

/// The user's item `id`, if it has that name: a mistaken number deletes
/// nothing.
async fn item(st: &AppState, user: i64, id: i64, name: &str) -> ApiResult<Item> {
    let i = trash::item(st, user, id).await?;
    if name_of(&i) == name {
        Ok(i)
    } else {
        Err(ApiError::NotFound)
    }
}

fn base(u: &User) -> String {
    let mut base = "/remote.php/dav/trashbin/".to_string();
    dav::encode_path_into(&mut base, &u.username);
    base + "/trash/"
}

fn add(out: &mut String, st: &AppState, base: &str, ask: &dav::PropFind, i: &Item) {
    let mut href = base.to_string();
    dav::encode_path_into(&mut href, &name_of(i));
    if i.is_dir {
        href.push('/');
    }
    let id = IDS + i.id;
    let mut p: Vec<Prop> = vec![
        (DAV, "displayname", name_of(i).into()),
        (DAV, "getlastmodified", http_date(i.deleted_at).into()),
        (DAV, "getetag", format!("\"trash-{}\"", i.id).into()),
        (OC, "id", format!("{id:08}{}", st.instance).into()),
        (OC, "fileid", id.into()),
        (OC, "permissions", "GD".into()),
        (OC, "size", i.size.into()),
        (NC, "has-preview", "false".into()),
        (NC, "trashbin-filename", i.name.as_str().into()),
        (
            NC,
            "trashbin-original-location",
            i.original_path.as_str().into(),
        ),
        (
            NC,
            "trashbin-deletion-time",
            i.deleted_at.timestamp().into(),
        ),
    ];
    if i.is_dir {
        p.push((DAV, "resourcetype", Value::Collection));
    } else {
        p.extend([
            (DAV, "resourcetype", "".into()),
            (DAV, "getcontentlength", i.size.into()),
            (DAV, "getcontenttype", media_type(&i.name).into()),
        ]);
    }
    dav::response(out, &href, ask, &p);
}
