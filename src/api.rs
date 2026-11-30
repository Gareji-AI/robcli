use std::collections::HashSet;

use reqwest::Url;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::auth::SessionCookie;
use crate::error::AppError;
use crate::traffic::{Clock, TrafficGuard};
use crate::transport::{HttpResponse, Request, Transport};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct User {
    pub id: u64,
    pub name: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Universe {
    id: u64,
    name: String,
    root_place_id: Option<u64>,
    is_active: Option<bool>,
    privacy_type: Option<String>,
    creator_type: Option<serde_json::Value>,
    creator_target_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    data: Vec<Universe>,
    next_page_cursor: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Experience {
    id: u64,
    name: String,
    root_place_id: Option<u64>,
    is_active: Option<bool>,
    privacy_type: Option<String>,
    dashboard_url: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Collection {
    scope: &'static str,
    archived: bool,
    pub count: usize,
    has_more: bool,
    experiences: Vec<Experience>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_id: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct GroupEntry {
    group: GroupInfo,
    role: GroupRole,
}

#[derive(Debug, Deserialize, Serialize)]
struct GroupInfo {
    id: u64,
    name: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct GroupRole {
    id: u64,
    name: String,
    rank: u32,
}

#[derive(Deserialize)]
struct Groups {
    data: Vec<GroupEntry>,
}

pub(crate) struct ListOptions<'a> {
    pub all: bool,
    pub archived: bool,
    pub limit: &'a str,
}

/// Validate one allowlisted configuration field against the published
/// `UniverseSettingsResponse` type. A wrong type, a nested object, or an
/// unsupported enum value stops the read instead of being echoed.
fn settings_field(key: &str, value: &serde_json::Value) -> Option<serde_json::Value> {
    use serde_json::Value;
    const ENUM_INT32: &[u32] = &[0, 1, 2, 3, 4];
    let enum_in = |allowed: &[u32]| -> Option<Value> {
        let number = value.as_u64()?;
        let number = u32::try_from(number).ok()?;
        allowed.contains(&number).then(|| Value::from(number))
    };
    let integer = || -> Option<Value> {
        let number = value.as_i64()?;
        Some(Value::from(number))
    };
    let boolean = || value.as_bool().map(Value::from);
    let string = || value.as_str().map(|text| Value::from(text.to_owned()));
    let id = || -> Option<Value> {
        let number = value.as_u64()?;
        valid_id(number).then(|| Value::from(number))
    };
    let device_list = || -> Option<Value> {
        let items = value.as_array()?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let number = u32::try_from(item.as_u64()?).ok()?;
            if !(1..=6).contains(&number) {
                return None;
            }
            out.push(Value::from(number));
        }
        Some(Value::Array(out))
    };
    let audience_list = || -> Option<Value> {
        let items = value.as_array()?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let number = u32::try_from(item.as_u64()?).ok()?;
            if !ENUM_INT32.contains(&number) {
                return None;
            }
            out.push(Value::from(number));
        }
        Some(Value::Array(out))
    };
    match key {
        "id" => id(),
        "name" | "promotionalText" | "privacyType" => string(),
        // Both fields are documented to be null when no value applies, so an
        // explicit null stays null instead of failing or inventing a default.
        "fiatBasePriceId" | "demoModeChangeableAfter" => {
            if value.is_null() {
                Some(Value::Null)
            } else {
                string()
            }
        }
        "allowPrivateServers"
        | "isMeshTextureApiAccessAllowed"
        | "isRewardedOnDemandAdsAllowed"
        | "isArchived"
        | "isFriendsOnly"
        | "isForSale"
        | "isStudioAccessToApisAllowed"
        | "isForSaleInFiat"
        | "demoModeEnabled" => boolean(),
        "privateServerPrice" | "price" => integer(),
        "universeAvatarType" => enum_in(&[1, 2, 3]),
        "universeScaleType"
        | "universeAnimationType"
        | "universeCollisionType"
        | "universeBodyType"
        | "universeJointPositioningType" => enum_in(&[1, 2]),
        "genre" => enum_in(&(0..=14).collect::<Vec<_>>()),
        "fiatModerationStatus" => enum_in(ENUM_INT32),
        "playableDevices" => device_list(),
        "audiences" => audience_list(),
        _ => None,
    }
}

fn valid_id(id: u64) -> bool {
    (1..=i64::MAX as u64).contains(&id)
}

/// Owner namespaces are reported as an integer enum or its name. Anything else
/// is contradictory metadata, not an ownership claim.
fn owner_kind(value: &serde_json::Value) -> Option<&'static str> {
    match value {
        serde_json::Value::Number(_) => value.as_u64().and_then(|n| match n {
            1 => Some("User"),
            2 => Some("Group"),
            _ => None,
        }),
        serde_json::Value::String(text) => match text.as_str() {
            "User" => Some("User"),
            "Group" => Some("Group"),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) struct Api<T: Transport> {
    pub transport: T,
    cookie: SessionCookie,
    csrf: Option<reqwest::header::HeaderValue>,
    csrf_replayed: bool,
}

impl<T: Transport> Api<T> {
    pub fn into_cookie(self) -> SessionCookie {
        self.cookie
    }

    pub fn new(transport: T, cookie: SessionCookie) -> Self {
        Self {
            transport,
            cookie,
            csrf: None,
            csrf_replayed: false,
        }
    }

    fn read<R: DeserializeOwned, C: Clock>(
        &mut self,
        url: Url,
        guard: &mut TrafficGuard<C>,
    ) -> Result<R, AppError> {
        let request = Request::new(url, self.cookie.header()?)?;
        self.send(request, guard)
    }

    fn send<R: DeserializeOwned, C: Clock>(
        &mut self,
        request: Request,
        guard: &mut TrafficGuard<C>,
    ) -> Result<R, AppError> {
        guard.reserve()?;
        let response = self.transport.send(request)?;
        Self::decode(&response)
    }

    fn decode<R: DeserializeOwned>(response: &HttpResponse) -> Result<R, AppError> {
        if response.challenge {
            return Err(AppError::network(
                "interactive_challenge_required",
                "Roblox requested additional authentication. No challenge bypass was attempted.",
            ));
        }
        if !(200..300).contains(&response.status) {
            let code = match response.status {
                300..=399 => "redirect_refused",
                401 => "session_rejected",
                403 => "permission_or_challenge_required",
                429 => "rate_limited",
                500..=599 => "server_error",
                _ => "api_request_failed",
            };
            let mut error = AppError::network(
                code,
                "Roblox refused the read-only request. No retry or alternate credential was used.",
            );
            error.http_status = Some(response.status);
            error.retry_after_seconds = response.retry_after_seconds;
            return Err(error);
        }
        serde_json::from_slice(&response.body).map_err(|_| {
            AppError::network(
                "invalid_response",
                "The API response did not match the expected JSON shape.",
            )
        })
    }

    pub fn key_post<R: DeserializeOwned, C: Clock>(
        &mut self,
        create: bool,
        body: serde_json::Value,
        allow_csrf: bool,
        guard: &mut TrafficGuard<C>,
    ) -> Result<R, AppError> {
        loop {
            let request = Request::key_post(
                create,
                body.clone(),
                self.cookie.header()?,
                self.csrf.clone(),
            )?;
            guard.reserve()?;
            let response = match self.transport.send(request) {
                Ok(response) => response,
                Err(error) if create => return Err(unknown_creation(error.http_status)),
                Err(error) => return Err(error),
            };
            if response.challenge {
                return Err(AppError::network(
                    "interactive_challenge_required",
                    "Roblox requested additional authentication. No challenge bypass was attempted.",
                ));
            }
            if response.status == 403 && response.csrf.is_some() {
                if allow_csrf && !self.csrf_replayed {
                    self.csrf = response.csrf.clone();
                    self.csrf_replayed = true;
                    continue;
                }
                // The request was sent and the provider answered HTTP 403, so
                // this is an HTTP failure (exit 3) carrying the status, not a
                // local refusal before any request.
                return Err(AppError::http(
                    "csrf_required",
                    "Roblox refused the request with a CSRF challenge.",
                    "An explicitly requested --allow-csrf-handshake permits one token-validation replay only; no other retry or authentication bypass is allowed.",
                    403,
                    response.retry_after_seconds,
                ));
            }
            if create
                && ((300..400).contains(&response.status)
                    || response.status == 408
                    || response.status == 429
                    || response.status >= 500)
            {
                return Err(unknown_creation(Some(response.status)));
            }
            match Self::decode(&response) {
                Ok(value) => return Ok(value),
                Err(_) if create && (200..300).contains(&response.status) => {
                    return Err(unknown_creation(Some(response.status)));
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub fn keys<C: Clock>(
        &mut self,
        group: Option<u64>,
        all: bool,
        allow_csrf: bool,
        guard: &mut TrafficGuard<C>,
    ) -> Result<serde_json::Value, AppError> {
        let mut keys = Vec::new();
        let mut cursor = String::new();
        let mut seen = HashSet::new();
        loop {
            let mut body = serde_json::json!({ "cursor": cursor, "limit": 100, "reverse": false });
            if let Some(group) = group {
                body["groupId"] = group.into();
            }
            let page: KeyPage = self.key_post(false, body, allow_csrf, guard)?;
            for key in page.cloud_auth_info {
                // `ownerId` is the User or Group ID selected by `ownerType`.
                if key.owner_id.is_some_and(|id| !valid_id(id)) {
                    return Err(AppError::network(
                        "invalid_response",
                        "An API key entry carried an owner ID outside the positive signed 64-bit range.",
                    ));
                }
                let props = key.cloud_auth_user_configured_properties;
                keys.push(serde_json::json!({ "id": key.id, "ownerId": key.owner_id, "ownerType": key.owner_type,
                    "name": props.as_ref().and_then(|p| p.name.as_deref()), "isEnabled": props.as_ref().and_then(|p| p.is_enabled),
                    "expirationTime": props.as_ref().and_then(|p| p.expiration_time.as_deref()) }));
            }
            cursor = page.next_cursor.unwrap_or_default();
            if !cursor.is_empty() && (!seen.insert(cursor.clone()) || cursor.len() > 4096) {
                return Err(AppError::network(
                    "pagination_stopped",
                    "Key pagination is incomplete or repeated.",
                ));
            }
            if !all || cursor.is_empty() {
                break;
            }
        }
        Ok(serde_json::json!({ "keys": keys, "groupId": group, "hasMore": !cursor.is_empty() }))
    }

    pub fn confirm_account<C: Clock>(
        &mut self,
        expected: u64,
        guard: &mut TrafficGuard<C>,
    ) -> Result<User, AppError> {
        let user = self.whoami(guard)?;
        if user.id != expected {
            return Err(AppError::new(
                "account_confirmation_mismatch",
                "The manually authenticated browser is not the originally verified account.",
                "Stop. No CSV action, owner fallback, or alternate-account retry is attempted.",
            ));
        }
        Ok(user)
    }

    pub fn whoami<C: Clock>(&mut self, guard: &mut TrafficGuard<C>) -> Result<User, AppError> {
        let user: User = self.read(
            Url::parse("https://users.roblox.com/v1/users/authenticated").unwrap(),
            guard,
        )?;
        if !valid_id(user.id) || user.name.is_empty() {
            return Err(AppError::network(
                "invalid_identity",
                "The authenticated-user response was not recognized.",
            ));
        }
        Ok(user)
    }

    pub fn experiences<C: Clock>(
        &mut self,
        options: ListOptions<'_>,
        user: u64,
        guard: &mut TrafficGuard<C>,
    ) -> Result<Collection, AppError> {
        self.collection(options, None, Some(user), guard)
    }

    pub fn groups<C: Clock>(
        &mut self,
        user_id: u64,
        guard: &mut TrafficGuard<C>,
    ) -> Result<Vec<GroupEntry>, AppError> {
        if user_id == 0 || user_id > i64::MAX as u64 {
            return Err(AppError::new(
                "invalid_identity",
                "The signed-in user ID is outside the signed 64-bit contract.",
                "Stop. No group request was sent.",
            ));
        }
        let groups: Groups = self.read(
            Url::parse_with_params(
                &format!("https://groups.roblox.com/v2/users/{user_id}/groups/roles"),
                [
                    ("includeLocked", "false"),
                    ("includeNotificationPreferences", "false"),
                    ("discoveryType", "0"),
                ],
            )
            .unwrap(),
            guard,
        )?;
        // Authenticated Group and Role IDs are signed int64 in the published
        // schema. The Guest role is the only documented role ID of zero.
        if groups.data.iter().any(|entry| {
            !valid_id(entry.group.id)
                || entry.group.name.is_empty()
                || entry.role.id > i64::MAX as u64
                || (entry.role.id == 0 && entry.role.rank != 0)
                || entry.role.name.is_empty()
        }) {
            return Err(AppError::network(
                "invalid_response",
                "A group or role entry was outside the signed 64-bit contract.",
            ));
        }
        Ok(groups.data)
    }

    pub fn verify_experience_owner<C: Clock>(
        &mut self,
        universe: u64,
        user: u64,
        group: Option<u64>,
        guard: &mut TrafficGuard<C>,
    ) -> Result<(), AppError> {
        // The published universe metadata route accepts the anonymous security
        // alternative, so the session cookie is not attached to this read.
        let request = Request::universe_metadata(
            Url::parse(&format!(
                "https://develop.roblox.com/v1/universes/{universe}"
            ))
            .unwrap(),
        )?;
        let info: serde_json::Value = self.send(request, guard)?;
        let (kind, owner) = group.map(|id| ("Group", id)).unwrap_or(("User", user));
        if info["id"].as_u64() != Some(universe)
            || info.get("creatorType").and_then(owner_kind) != Some(kind)
            || info["creatorTargetId"].as_u64() != Some(owner)
        {
            return Err(AppError::new(
                "experience_owner_mismatch",
                "The experience does not match the explicitly selected owner.",
                "Select the correct group and experience. No settings query, chart action or owner fallback was attempted.",
            ));
        }
        Ok(())
    }

    pub fn settings<C: Clock>(
        &mut self,
        universe: u64,
        user: u64,
        group: Option<u64>,
        guard: &mut TrafficGuard<C>,
    ) -> Result<serde_json::Value, AppError> {
        self.verify_experience_owner(universe, user, group, guard)?;
        let raw: serde_json::Value = self.read(
            Url::parse(&format!(
                "https://develop.roblox.com/v1/universes/{universe}/configuration"
            ))
            .unwrap(),
            guard,
        )?;
        if raw["id"].as_u64() != Some(universe) {
            return Err(AppError::network(
                "configuration_target_mismatch",
                "The configuration did not identify the selected experience.",
            ));
        }
        // Positive projection from the published UniverseSettingsResponse schema.
        // Each field is typed here, so a wrong-typed value or nested object stops
        // the read instead of being echoed. Unknown future fields, including any
        // unexpected secret field, are not copied.
        const FIELDS: &[&str] = &[
            "id",
            "name",
            "promotionalText",
            "allowPrivateServers",
            "privateServerPrice",
            "isMeshTextureApiAccessAllowed",
            "isRewardedOnDemandAdsAllowed",
            "universeAvatarType",
            "universeScaleType",
            "universeAnimationType",
            "universeCollisionType",
            "universeBodyType",
            "universeJointPositioningType",
            "isArchived",
            "isFriendsOnly",
            "genre",
            "playableDevices",
            "isForSale",
            "price",
            "isStudioAccessToApisAllowed",
            "privacyType",
            "isForSaleInFiat",
            "fiatBasePriceId",
            "fiatModerationStatus",
            "audiences",
            "demoModeEnabled",
            "demoModeChangeableAfter",
        ];
        let mut settings = serde_json::Map::new();
        for key in FIELDS {
            let Some(value) = raw.get(*key) else {
                continue;
            };
            let projected = settings_field(key, value).ok_or_else(|| {
                AppError::network(
                    "invalid_response",
                    "The configuration response did not match the published field types. No raw value is printed.",
                )
            })?;
            settings.insert((*key).to_owned(), projected);
        }
        let mut output = crate::dashboard::links(universe, group);
        output["settings"] = serde_json::Value::Object(settings);
        Ok(output)
    }

    pub fn group_experiences<C: Clock>(
        &mut self,
        group: u64,
        options: ListOptions<'_>,
        guard: &mut TrafficGuard<C>,
    ) -> Result<Collection, AppError> {
        self.collection(options, Some(group), None, guard)
    }

    /// Owner metadata of a returned row has to agree with the selected
    /// collection. A missing or contradictory owner is not labelled as owned.
    fn owner_matches(universe: &Universe, group: Option<u64>, user: Option<u64>) -> bool {
        let Some(kind) = universe.creator_type.as_ref().and_then(owner_kind) else {
            return false;
        };
        let expected = if group.is_some() { "Group" } else { "User" };
        let target = group.or(user);
        kind == expected
            && target.is_some()
            && universe.creator_target_id == target
            && valid_id(universe.id)
    }

    fn collection<C: Clock>(
        &mut self,
        options: ListOptions<'_>,
        group: Option<u64>,
        user: Option<u64>,
        guard: &mut TrafficGuard<C>,
    ) -> Result<Collection, AppError> {
        let limit: usize = if ["10", "25", "50", "100"].contains(&options.limit) {
            options.limit.parse().unwrap_or(0)
        } else {
            return Err(AppError::new(
                "invalid_limit",
                "Page size must be 10, 25, 50, or 100.",
                "Use a supported page size. This does not raise the request budget.",
            ));
        };
        if let Some(owner) = group.or(user)
            && !valid_id(owner)
        {
            return Err(AppError::new(
                "invalid_identity",
                "The selected collection owner is outside the signed 64-bit contract.",
                "Stop. No collection request was sent.",
            ));
        }
        let mut experiences = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        let mut seen_ids = HashSet::new();
        loop {
            let mut url = match group {
                Some(id) => Url::parse(&format!(
                    "https://develop.roblox.com/v1/groups/{id}/universes"
                ))
                .unwrap(),
                None => Url::parse("https://develop.roblox.com/v1/user/universes").unwrap(),
            };
            {
                let mut query = url.query_pairs_mut();
                query.append_pair(
                    "isArchived",
                    if options.archived { "true" } else { "false" },
                );
                query.append_pair("limit", options.limit);
                query.append_pair("sortOrder", "Desc");
                if let Some(cursor) = cursor.as_deref() {
                    query.append_pair("cursor", cursor);
                }
            }
            let page: Page = self.read(url, guard)?;
            // An oversized page is a malformed response, not a longer collection.
            if page.data.len() > limit {
                return Err(AppError::network(
                    "invalid_response",
                    "An experience page was larger than the requested limit.",
                ));
            }
            for universe in page.data {
                if !valid_id(universe.id) || universe.name.is_empty() {
                    return Err(AppError::network(
                        "invalid_response",
                        "An experience entry was not recognized.",
                    ));
                }
                // `rootPlaceId` is an int64 Place ID; an absent one stays null.
                if universe.root_place_id.is_some_and(|id| !valid_id(id)) {
                    return Err(AppError::network(
                        "invalid_response",
                        "An experience entry carried a root Place ID outside the positive signed 64-bit range.",
                    ));
                }
                if !Self::owner_matches(&universe, group, user) {
                    return Err(AppError::network(
                        "invalid_response",
                        "A returned experience did not identify the selected collection owner.",
                    ));
                }
                if !seen_ids.insert(universe.id) {
                    return Err(AppError::network(
                        "invalid_response",
                        "The same Universe appeared more than once in the collection.",
                    ));
                }
                experiences.push(Experience {
                    dashboard_url: format!(
                        "https://create.roblox.com/dashboard/creations/experiences/{}/overview",
                        universe.id
                    ),
                    id: universe.id,
                    name: universe.name,
                    root_place_id: universe.root_place_id,
                    is_active: universe.is_active,
                    privacy_type: universe.privacy_type,
                });
            }
            cursor = page.next_page_cursor.filter(|value| !value.is_empty());
            if let Some(next) = cursor.as_ref()
                && (next.len() > 4096 || !seen.insert(next.clone()))
            {
                return Err(AppError::network(
                    "pagination_stopped",
                    "Pagination repeated or returned an oversized cursor. The listing is incomplete.",
                ));
            }
            if !options.all || cursor.is_none() {
                break;
            }
        }
        Ok(Collection {
            scope: if group.is_some() {
                "group-owned"
            } else {
                "user-owned"
            },
            archived: options.archived,
            count: experiences.len(),
            has_more: cursor.is_some(),
            experiences,
            group_id: group,
        })
    }
}

fn unknown_creation(status: Option<u16>) -> AppError {
    let mut error = AppError::network(
        "creation_outcome_unknown",
        "Key creation may have succeeded. No request was retried.",
    );
    error.http_status = status;
    error.hint = "Inspect the Dashboard's key list before doing anything else. Do not resubmit create, rotate credentials, or delete a reserved secret file to force another attempt.";
    error
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyPage {
    cloud_auth_info: Vec<KeyMeta>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyMeta {
    id: String,
    owner_id: Option<u64>,
    owner_type: Option<String>,
    cloud_auth_user_configured_properties: Option<KeyProperties>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyProperties {
    name: Option<String>,
    is_enabled: Option<bool>,
    expiration_time: Option<String>,
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::json;

    use super::*;
    use crate::traffic::tests::FakeClock;

    #[derive(Default)]
    struct FakeTransport {
        replies: VecDeque<HttpResponse>,
        requests: Vec<Url>,
        records: Vec<serde_json::Value>,
    }

    impl Transport for FakeTransport {
        fn send(&mut self, request: Request) -> Result<HttpResponse, AppError> {
            self.records.push(request.snapshot());
            self.requests.push(request.url().clone());
            Ok(self
                .replies
                .pop_front()
                .expect("unexpected request in offline test"))
        }
    }

    fn response(value: serde_json::Value) -> HttpResponse {
        HttpResponse {
            status: 200,
            retry_after_seconds: None,
            csrf: None,
            challenge: false,
            body: serde_json::to_vec(&value).unwrap(),
        }
    }

    fn owned_page(owner: (&str, u64), id: u64, next: Option<&str>) -> HttpResponse {
        response(
            json!({ "data": [{ "id": id, "name": "synthetic experience", "rootPlaceId": 2, "isActive": false, "privacyType": "Private", "creatorType": owner.0, "creatorTargetId": owner.1 }], "nextPageCursor": next }),
        )
    }

    fn page(id: u64, next: Option<&str>) -> HttpResponse {
        owned_page(("User", 1), id, next)
    }

    fn api(replies: Vec<HttpResponse>) -> Api<FakeTransport> {
        Api::new(
            FakeTransport {
                replies: replies.into(),
                ..Default::default()
            },
            SessionCookie::synthetic(),
        )
    }

    #[test]
    fn identity_uses_only_the_fixed_authenticated_user_endpoint() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![response(
            json!({ "id": 1, "name": "mock", "displayName": "Mock" }),
        )]);
        assert_eq!(api.whoami(&mut guard).unwrap().id, 1);
        assert_eq!(
            api.transport.requests[0].as_str(),
            "https://users.roblox.com/v1/users/authenticated"
        );
    }

    #[test]
    fn groups_list_sends_the_required_query_and_rejects_other_shapes() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![response(json!({ "data": [] }))]);
        assert!(api.groups(77, &mut guard).unwrap().is_empty());
        let pairs: std::collections::HashMap<_, _> =
            api.transport.requests[0].query_pairs().collect();
        assert_eq!(
            pairs.get("includeLocked").map(|v| v.as_ref()),
            Some("false")
        );
        assert_eq!(
            pairs
                .get("includeNotificationPreferences")
                .map(|v| v.as_ref()),
            Some("false")
        );
        assert_eq!(pairs.get("discoveryType").map(|v| v.as_ref()), Some("0"));
        assert_eq!(api.transport.requests.len(), 1);
        let header = SessionCookie::synthetic().header().unwrap();
        let base = "https://groups.roblox.com/v2/users/77/groups/roles";
        let good = format!(
            "{base}?includeLocked=false&includeNotificationPreferences=false&discoveryType=0"
        );
        assert!(Request::new(Url::parse(&good).unwrap(), header.clone()).is_ok());
        for url in [
            base.to_owned(),
            format!("{good}&extra=1"),
            format!("{base}?includeLocked=false&includeLocked=false&includeNotificationPreferences=false&discoveryType=0"),
            format!("{base}?includeLocked=true&includeNotificationPreferences=false&discoveryType=0"),
            format!("{base}?includeLocked=false&includeNotificationPreferences=true&discoveryType=0"),
            format!("{base}?includeLocked=false&includeNotificationPreferences=false&discoveryType=1"),
            "https://groups.roblox.com/v2/users/9223372036854775808/groups/roles?includeLocked=false&includeNotificationPreferences=false&discoveryType=0".to_owned(),
        ] {
            assert!(
                Request::new(Url::parse(&url).unwrap(), header.clone()).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn reauthenticated_browser_must_match_the_original_account() {
        for id in [1, 99] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(json!({ "id": id, "name": "synthetic" }))]);
            match api.confirm_account(1, &mut guard) {
                Ok(user) => assert_eq!(user.id, 1),
                Err(error) => {
                    assert_eq!(id, 99);
                    assert_eq!(error.code, "account_confirmation_mismatch");
                }
            }
            assert_eq!(api.transport.requests.len(), 1);
        }
    }

    #[test]
    fn canonical_browser_url_still_requires_a_server_verified_group_owner() {
        for owner in [42, 99] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(
                json!({ "id": 77, "creatorType": "Group", "creatorTargetId": owner }),
            )]);
            let result = api.verify_experience_owner(77, 1, Some(42), &mut guard);
            assert_eq!(result.is_ok(), owner == 42);
            assert_eq!(api.transport.requests.len(), 1);
            assert_eq!(api.transport.requests[0].path(), "/v1/universes/77");
        }
    }

    #[test]
    fn group_selection_uses_the_verified_group_route_and_explicit_scope() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![owned_page(("Group", 42), 1, None)]);
        let output = api
            .group_experiences(
                42,
                ListOptions {
                    all: false,
                    archived: true,
                    limit: "25",
                },
                &mut guard,
            )
            .unwrap();
        assert_eq!(output.scope, "group-owned");
        assert_eq!(output.group_id, Some(42));
        assert_eq!(api.transport.requests[0].path(), "/v1/groups/42/universes");
        assert!(
            api.transport.requests[0]
                .query_pairs()
                .any(|(k, v)| k == "isArchived" && v == "true")
        );
    }

    #[test]
    fn settings_are_read_only_after_the_explicit_owner_matches() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![
            response(
                json!({ "id": 77, "name": "Mock", "creatorType": "Group", "creatorTargetId": 42 }),
            ),
            response(
                json!({ "id": 77, "name": "Mock", "privateServerPrice": 0, "apikeySecret": "must-not-appear" }),
            ),
        ]);
        let output = api.settings(77, 1, Some(42), &mut guard).unwrap();
        assert_eq!(
            api.transport.requests[1].path(),
            "/v1/universes/77/configuration"
        );
        assert_eq!(output["settings"]["privateServerPrice"], 0);
        assert!(output["settings"].get("apikeySecret").is_none());
        assert_eq!(
            output["settingsUrl"],
            "https://create.roblox.com/dashboard/creations/experiences/77/configure?groupId=42"
        );
    }

    #[test]
    fn key_listing_projects_metadata_without_secret_or_preview() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![response(json!({
            "cloudAuthInfo": [{ "id": "key-id", "apikeySecret": "never-output", "apikeySecretPreview": "never-output", "cloudAuthUserConfiguredProperties": { "name": "analytics-read", "isEnabled": true } }],
            "nextCursor": null
        }))]);
        let output = api.keys(Some(42), false, false, &mut guard).unwrap();
        assert_eq!(output["keys"][0]["id"], "key-id");
        assert!(!output.to_string().contains("never-output"));
        assert_eq!(
            api.transport.requests[0].path(),
            "/cloud-authentication/v1/apiKeys"
        );
        assert_eq!(api.transport.records[0]["method"], "POST");
        assert_eq!(
            api.transport.records[0]["body"],
            json!({ "cursor": "", "limit": 100, "reverse": false, "groupId": 42 })
        );
    }

    fn csrf() -> HttpResponse {
        let mut value = reqwest::header::HeaderValue::from_static("synthetic-csrf");
        value.set_sensitive(true);
        HttpResponse {
            status: 403,
            retry_after_seconds: None,
            csrf: Some(value),
            challenge: false,
            body: Vec::new(),
        }
    }

    #[test]
    fn csrf_exchange_is_explicit_and_capped_at_one_replay() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut refused = api(vec![csrf()]);
        assert_eq!(
            refused
                .keys(None, false, false, &mut guard)
                .unwrap_err()
                .code,
            "csrf_required"
        );
        assert_eq!(refused.transport.requests.len(), 1);
        drop(guard);

        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut allowed = api(vec![
            csrf(),
            response(json!({ "cloudAuthInfo": [], "nextCursor": null })),
        ]);
        allowed.keys(None, false, true, &mut guard).unwrap();
        assert_eq!(allowed.transport.requests.len(), 2);
        assert_eq!(allowed.transport.records[0]["csrfAttached"], false);
        assert_eq!(allowed.transport.records[1]["csrfAttached"], true);
        assert_eq!(
            allowed.transport.records[0]["body"],
            allowed.transport.records[1]["body"]
        );

        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut twice = api(vec![csrf(), csrf()]);
        assert_eq!(
            twice.keys(None, false, true, &mut guard).unwrap_err().code,
            "csrf_required"
        );
        assert_eq!(twice.transport.requests.len(), 2);
    }

    #[test]
    fn csrf_refusals_are_http_failures_with_the_received_status() {
        // The provider answered HTTP 403, so the failure carries the status and
        // exit code 3. Exit code 2 is reserved for refusals before a request.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut refused = api(vec![csrf()]);
        let error = refused.keys(None, false, false, &mut guard).unwrap_err();
        assert_eq!(error.code, "csrf_required");
        assert_eq!(error.http_status, Some(403));
        assert_eq!(error.exit_code, 3);
        assert_eq!(refused.transport.requests.len(), 1);
        drop(guard);

        // The same applies once the single permitted replay is exhausted.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut twice = api(vec![csrf(), csrf()]);
        let error = twice.keys(None, false, true, &mut guard).unwrap_err();
        assert_eq!(error.code, "csrf_required");
        assert_eq!(error.http_status, Some(403));
        assert_eq!(error.exit_code, 3);
        assert_eq!(twice.transport.requests.len(), 2);
    }

    #[test]
    fn auth_challenges_are_not_replayed_and_uncertain_creation_is_not_retried() {
        for status in [302, 408, 429, 500, 503] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut reply = response(json!({}));
            reply.status = status;
            let mut api = api(vec![reply]);
            let result: Result<crate::keys::Created, _> =
                api.key_post(true, json!({}), true, &mut guard);
            assert_eq!(result.err().unwrap().code, "creation_outcome_unknown");
            assert_eq!(api.transport.requests.len(), 1);
        }
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut challenge = csrf();
        challenge.challenge = true;
        let mut api = api(vec![challenge]);
        assert_eq!(
            api.keys(None, false, true, &mut guard).unwrap_err().code,
            "interactive_challenge_required"
        );
        assert_eq!(api.transport.requests.len(), 1);
    }

    #[test]
    fn wrong_group_stops_before_reading_settings() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![response(
            json!({ "id": 77, "creatorType": "Group", "creatorTargetId": 99 }),
        )]);
        assert_eq!(
            api.settings(77, 1, Some(42), &mut guard).unwrap_err().code,
            "experience_owner_mismatch"
        );
        assert_eq!(api.transport.requests.len(), 1);
    }

    #[test]
    fn pages_with_encoded_cursors_and_preserves_archive_filter() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let cursor = "x&redirect=https://example.com/?secret=synthetic";
        let mut api = api(vec![page(1, Some(cursor)), page(2, None)]);
        let collection = api
            .experiences(
                ListOptions {
                    all: true,
                    archived: true,
                    limit: "25",
                },
                1,
                &mut guard,
            )
            .unwrap();
        assert_eq!(collection.count, 2);
        assert!(!collection.has_more);
        assert!(collection.archived);
        assert_eq!(
            api.transport.requests[1].host_str(),
            Some("develop.roblox.com")
        );
        let query: std::collections::HashMap<_, _> =
            api.transport.requests[1].query_pairs().collect();
        assert_eq!(
            query.get("cursor").map(|value| value.as_ref()),
            Some(cursor)
        );
        assert_eq!(
            query.get("isArchived").map(|value| value.as_ref()),
            Some("true")
        );
    }

    #[test]
    fn one_page_does_not_claim_completion_when_more_results_exist() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![page(1, Some("next"))]);
        let collection = api
            .experiences(
                ListOptions {
                    all: false,
                    archived: false,
                    limit: "100",
                },
                1,
                &mut guard,
            )
            .unwrap();
        assert!(collection.has_more);
        assert_eq!(api.transport.requests.len(), 1);
    }

    #[test]
    fn repeated_cursors_stop_without_an_extra_request() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![page(1, Some("same")), page(2, Some("same"))]);
        let error = api
            .experiences(
                ListOptions {
                    all: true,
                    archived: false,
                    limit: "100",
                },
                1,
                &mut guard,
            )
            .unwrap_err();
        assert_eq!(error.code, "pagination_stopped");
        assert_eq!(api.transport.requests.len(), 2);
    }

    #[test]
    fn endless_pages_cannot_exceed_five_requests_or_claim_success() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let replies = (1..=5)
            .map(|id| page(id, Some(&format!("cursor-{id}"))))
            .collect();
        let mut api = api(replies);
        let error = api
            .experiences(
                ListOptions {
                    all: true,
                    archived: false,
                    limit: "100",
                },
                1,
                &mut guard,
            )
            .unwrap_err();
        assert_eq!(error.code, "traffic_budget_exhausted");
        assert_eq!(api.transport.requests.len(), 5);
    }

    #[test]
    fn authenticated_identity_and_group_ids_use_the_signed_contract() {
        let max = i64::MAX as u64;
        for (id, ok) in [
            (max, true),
            (1, true),
            (0, false),
            (max + 1, false),
            (u64::MAX, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(json!({ "id": id, "name": "synthetic" }))]);
            let result = api.whoami(&mut guard);
            assert_eq!(result.is_ok(), ok, "{id}");
            if !ok {
                assert_eq!(result.unwrap_err().code, "invalid_identity");
            }
            assert_eq!(api.transport.requests.len(), 1);
        }
        for (group, role, rank, ok) in [
            (max, max, 1, true),
            (42, 0, 0, true),
            (42, 0, 1, false),
            (max + 1, 1, 1, false),
            (42, u64::MAX, 1, false),
            (0, 1, 1, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(json!({"data":[{
                "group": {"id": group, "name": "Synthetic"},
                "role": {"id": role, "name": "Synthetic role", "rank": rank}
            }]}))]);
            let result = api.groups(1, &mut guard);
            assert_eq!(result.is_ok(), ok, "{group}/{role}/{rank}");
            if !ok {
                assert_eq!(result.unwrap_err().code, "invalid_response");
            }
        }
    }

    #[test]
    fn settings_reject_wrong_typed_allowlisted_fields_without_echoing_nested_values() {
        let cases = [
            json!({"id": 77, "name": { "apikeySecret": "synthetic-private-value" }}),
            json!({"id": 77, "playableDevices": [{ "cookie": "synthetic-private-value" }]}),
            json!({"id": 77, "audiences": [99]}),
            json!({"id": 77, "isArchived": "yes"}),
            json!({"id": 77, "price": null}),
        ];
        for settings in cases {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![
                response(json!({ "id": 77, "creatorType": "Group", "creatorTargetId": 42 })),
                response(settings),
            ]);
            let error = api.settings(77, 1, Some(42), &mut guard).unwrap_err();
            assert_eq!(error.code, "invalid_response");
            assert!(
                !serde_json::to_string(&error)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
        // A valid typed response with nullable and enum values still projects.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![
            response(json!({ "id": 77, "creatorType": "User", "creatorTargetId": 1 })),
            response(json!({
                "id": 77, "name": "Synthetic", "genre": 0, "playableDevices": [1, 3],
                "audiences": [4], "fiatBasePriceId": null, "demoModeChangeableAfter": null,
                "playableDevicesSecret": "must-not-appear"
            })),
        ]);
        let output = api.settings(77, 1, None, &mut guard).unwrap();
        assert_eq!(output["settings"]["playableDevices"], json!([1, 3]));
        assert_eq!(output["settings"]["audiences"], json!([4]));
        assert_eq!(output["settings"]["genre"], 0);
        assert!(output["settings"].get("playableDevicesSecret").is_none());
    }

    #[test]
    fn group_experience_collection_rejects_a_different_returned_owner() {
        for (creator_type, target) in [("Group", 99u64), ("User", 1), ("Group", 42)] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(json!({
                "data": [{
                    "id": 77, "name": "Row", "rootPlaceId": 88,
                    "creatorType": creator_type, "creatorTargetId": target
                }],
                "nextPageCursor": null
            }))]);
            let result = api.group_experiences(
                42,
                ListOptions {
                    all: false,
                    archived: false,
                    limit: "10",
                },
                &mut guard,
            );
            match (creator_type, target) {
                ("Group", 42) => assert!(result.is_ok()),
                _ => assert_eq!(result.unwrap_err().code, "invalid_response"),
            }
        }
        // Missing owner metadata is not reported as group-owned.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![response(json!({
            "data": [{ "id": 77, "name": "Row", "rootPlaceId": 88 }],
            "nextPageCursor": null
        }))]);
        assert_eq!(
            api.group_experiences(
                42,
                ListOptions {
                    all: false,
                    archived: false,
                    limit: "10"
                },
                &mut guard,
            )
            .unwrap_err()
            .code,
            "invalid_response"
        );
    }

    #[test]
    fn experience_collections_reject_oversized_and_duplicated_pages() {
        let options = || ListOptions {
            all: false,
            archived: false,
            limit: "10",
        };
        let rows: Vec<_> = (1..=11)
            .map(|id| {
                json!({"id": id, "name": format!("Experience {id}"), "creatorType": "User", "creatorTargetId": 1})
            })
            .collect();
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut oversized = api(vec![response(
            json!({ "data": rows, "nextPageCursor": null }),
        )]);
        assert_eq!(
            oversized
                .experiences(options(), 1, &mut guard)
                .unwrap_err()
                .code,
            "invalid_response"
        );
        // One page that repeats an ID stops without another request.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut repeated = api(vec![response(json!({
            "data": [
                {"id": 77, "name": "First", "creatorType": "User", "creatorTargetId": 1},
                {"id": 77, "name": "Second", "creatorType": "User", "creatorTargetId": 1}
            ],
            "nextPageCursor": "next"
        }))]);
        assert_eq!(
            repeated
                .experiences(options(), 1, &mut guard)
                .unwrap_err()
                .code,
            "invalid_response"
        );
        assert_eq!(repeated.transport.requests.len(), 1);
        // A duplicate across followed pages stops at the second request.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut across = api(vec![page(77, Some("next")), page(77, None)]);
        assert_eq!(
            across
                .experiences(
                    ListOptions {
                        all: true,
                        ..options()
                    },
                    1,
                    &mut guard,
                )
                .unwrap_err()
                .code,
            "invalid_response"
        );
        assert_eq!(across.transport.requests.len(), 2);
        // Valid unique multi-page results still project.
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut unique = api(vec![page(1, Some("next")), page(2, None)]);
        let collection = unique
            .experiences(
                ListOptions {
                    all: true,
                    ..options()
                },
                1,
                &mut guard,
            )
            .unwrap();
        assert_eq!(collection.count, 2);
    }

    #[test]
    fn public_universe_metadata_read_keeps_owner_checks_without_the_cookie() {
        let root = tempfile::tempdir().unwrap();
        let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let mut api = api(vec![
            response(json!({ "id": 77, "creatorType": 2, "creatorTargetId": 42 })),
            response(json!({ "id": 77, "name": "Synthetic", "playableDevices": [1] })),
        ]);
        api.settings(77, 1, Some(42), &mut guard).unwrap();
        assert_eq!(api.transport.records[0]["cookieAttached"], false);
        assert_eq!(api.transport.records[0]["path"], "/v1/universes/77");
        // The configuration read stays session-authenticated.
        assert_eq!(api.transport.records[1]["cookieAttached"], true);
    }

    #[test]
    fn error_statuses_stop_once_and_never_echo_server_bodies() {
        for status in [302, 401, 403, 429, 500, 503] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![HttpResponse {
                status,
                retry_after_seconds: Some(60),
                csrf: None,
                challenge: false,
                body: b"sensitive-server-content".to_vec(),
            }]);
            let error = api.whoami(&mut guard).unwrap_err();
            assert_eq!(error.http_status, Some(status));
            assert_eq!(api.transport.requests.len(), 1);
            assert!(
                !serde_json::to_string(&error)
                    .unwrap()
                    .contains("sensitive-server-content")
            );
            let state: serde_json::Value =
                serde_json::from_slice(&std::fs::read(root.path().join("traffic.json")).unwrap())
                    .unwrap();
            assert_eq!(state["starts"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn malformed_json_and_invalid_identity_fail_without_leaking_body() {
        for body in [
            b"synthetic-sensitive-body".to_vec(),
            br#"{"id":0,"name":""}"#.to_vec(),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![HttpResponse {
                status: 200,
                retry_after_seconds: None,
                csrf: None,
                challenge: false,
                body,
            }]);
            let error = api.whoami(&mut guard).unwrap_err();
            assert!(!format!("{error:?}").contains("synthetic-sensitive-body"));
            assert_eq!(api.transport.requests.len(), 1);
        }
    }

    #[test]
    fn key_listing_bounds_the_owner_id() {
        // #61: `ownerId` is a User/Group ID inside the signed 64-bit contract.
        let over = i64::MAX as u64 + 1;
        let listing = |owner: serde_json::Value| {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let mut api = api(vec![response(json!({
                "cloudAuthInfo": [{"id": "key-id", "ownerId": owner, "ownerType": "User"}],
                "nextCursor": null
            }))]);
            let out = api.keys(None, false, false, &mut guard);
            (out, api.transport.requests.len())
        };
        for owner in [
            json!(0),
            json!(over),
            json!(u64::MAX),
            json!("1"),
            json!(1.5),
        ] {
            let (out, requests) = listing(owner.clone());
            let error = out.unwrap_err();
            assert_eq!(error.code, "invalid_response", "{owner}");
            assert!(!error.message.contains(&over.to_string()));
            assert_eq!(requests, 1, "validation must not add a request");
        }
        for owner in [json!(i64::MAX), json!(1), json!(null)] {
            let (out, _) = listing(owner.clone());
            assert_eq!(out.unwrap()["keys"][0]["ownerId"], owner);
        }
    }

    #[test]
    fn experience_collections_bound_the_root_place_id() {
        // #61: `rootPlaceId` is an int64 Place ID on both collection routes.
        let over = i64::MAX as u64 + 1;
        let collect = |root_place: serde_json::Value, group: bool| {
            let root = tempfile::tempdir().unwrap();
            let mut guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
            let (creator_type, target) = if group { ("Group", 42) } else { ("User", 1) };
            let mut api = api(vec![response(json!({
                "data": [{
                    "id": 77, "name": "Synthetic", "rootPlaceId": root_place,
                    "creatorType": creator_type, "creatorTargetId": target
                }],
                "nextPageCursor": null
            }))]);
            let options = ListOptions {
                all: false,
                archived: false,
                limit: "10",
            };
            let out = if group {
                api.group_experiences(42, options, &mut guard)
            } else {
                api.experiences(options, 1, &mut guard)
            }
            .map(|collection| serde_json::to_value(&collection).unwrap());
            (out, api.transport.requests.len())
        };
        for group in [false, true] {
            for root_place in [
                json!(0),
                json!(over),
                json!(u64::MAX),
                json!("88"),
                json!(8.5),
            ] {
                let (out, requests) = collect(root_place.clone(), group);
                let error = out.unwrap_err();
                assert_eq!(error.code, "invalid_response", "{root_place} group={group}");
                assert!(!error.message.contains(&over.to_string()));
                assert_eq!(requests, 1, "validation must not add a request");
            }
            for root_place in [json!(i64::MAX), json!(88), json!(null)] {
                let (out, _) = collect(root_place.clone(), group);
                assert_eq!(
                    out.unwrap()["experiences"][0]["rootPlaceId"],
                    root_place,
                    "group={group}"
                );
            }
        }
    }
}
