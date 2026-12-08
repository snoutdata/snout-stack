//! What the front door decides, with no socket in sight: which service a path belongs to, whether
//! a request may pass, and what the service behind it is told. Kept pure so every rule here is a
//! test.
//!
//! The rules are the hosted front door's, for one project that is always awake: the same five
//! path prefixes a client library has as string literals, the same paths open without a key, the
//! same header rewrites. What the hosted door does and this one does not is the part that only
//! exists because there are many projects and they sleep: resolving a project from the host name,
//! waking a paused one, and the plan gate.

use std::collections::BTreeMap;

use crate::keys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
	Rest,
	Graphql,
	Auth,
	Storage,
	Realtime,
	Functions,
	Push,
	Ai,
}

impl Service {
	/// The shared servers are multi-tenant, so they are told which project a request is for.
	pub fn is_shared(self) -> bool {
		matches!(
			self,
			Service::Storage | Service::Realtime | Service::Functions
		)
	}

	pub fn name(self) -> &'static str {
		match self {
			Service::Rest => "rest",
			Service::Graphql => "graphql",
			Service::Auth => "auth",
			Service::Storage => "storage",
			Service::Realtime => "realtime",
			Service::Functions => "functions",
			Service::Push => "push",
			Service::Ai => "ai",
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
	pub service: Service,
	/// The path the service sees: the prefix stripped and rebased, the query kept.
	pub upstream_path: String,
	/// Headers the prefix means whatever the client sent; applied last, so they win.
	pub fixed_headers: &'static [(&'static str, &'static str)],
}

struct Prefix {
	prefix: &'static str,
	service: Service,
	base: &'static str,
	headers: &'static [(&'static str, &'static str)],
}

/// Not a process: the GraphQL resolver is a Postgres function the data API calls, in the schema
/// this header names. `graphql_public` here; `prepare_headers` sends the database's own
/// (`GRAPHQL_SCHEMA`, `snout_graph` in the new layout).
const GRAPHQL_PROFILE: &[(&str, &str)] = &[("content-profile", "graphql_public")];

/// The schemas GraphQL's endpoint function may be in: the old layout's, then the new one's
/// (the own layout).
pub const GRAPHQL_SCHEMAS: [&str; 2] = ["graphql_public", "snout_graph"];

/// `GRAPHQL_SCHEMA`, checked: unset is the old layout's, and anything but the two is refused, since
/// the data API would answer every GraphQL request with a missing function.
pub fn graphql_schema(value: Option<&str>) -> Result<&'static str, String> {
	match value {
		None => Ok(GRAPHQL_SCHEMAS[0]),
		Some(name) => GRAPHQL_SCHEMAS
			.into_iter()
			.find(|known| *known == name)
			.ok_or_else(|| {
				format!("GRAPHQL_SCHEMA is graphql_public or snout_graph, not {name:?}")
			}),
	}
}

/// Longest first within a family, so a prefix is never shadowed by a shorter neighbour.
///
/// Two vocabularies (the own layout), as the hosted door serves them: the upstream
/// platform's prefixes (`/rest/v1` and its neighbours), which every client released so far carries,
/// and ours (`/v1/data` ...). Each pair reaches the same service with the same rebasing.
const PREFIXES: &[Prefix] = &[
	Prefix {
		prefix: "/rest/v1",
		service: Service::Rest,
		base: "",
		headers: &[],
	},
	Prefix {
		prefix: "/v1/data",
		service: Service::Rest,
		base: "",
		headers: &[],
	},
	Prefix {
		prefix: "/graphql/v1",
		service: Service::Graphql,
		base: "/rpc/graphql",
		headers: GRAPHQL_PROFILE,
	},
	Prefix {
		prefix: "/v1/graph",
		service: Service::Graphql,
		base: "/rpc/graphql",
		headers: GRAPHQL_PROFILE,
	},
	Prefix {
		prefix: "/auth/v1",
		service: Service::Auth,
		base: "",
		headers: &[],
	},
	Prefix {
		prefix: "/v1/identity",
		service: Service::Auth,
		base: "",
		headers: &[],
	},
	// The prefix is told back to storage so a resumable upload's `Location` is reachable, in the
	// vocabulary the client asked in.
	Prefix {
		prefix: "/storage/v1",
		service: Service::Storage,
		base: "",
		headers: &[("x-forwarded-prefix", "/storage/v1")],
	},
	Prefix {
		prefix: "/v1/files",
		service: Service::Storage,
		base: "",
		headers: &[("x-forwarded-prefix", "/v1/files")],
	},
	// Broadcast over HTTP. Exactly this path under `/api`: the tenant API beside it is the
	// server's admin surface and is never reachable from outside. `/v1/live/signal` is its new name.
	Prefix {
		prefix: "/realtime/v1/api/broadcast",
		service: Service::Realtime,
		base: "/api/broadcast",
		headers: &[],
	},
	Prefix {
		prefix: "/v1/live/signal",
		service: Service::Realtime,
		base: "/api/broadcast",
		headers: &[],
	},
	Prefix {
		prefix: "/realtime/v1",
		service: Service::Realtime,
		base: "/socket",
		headers: &[],
	},
	Prefix {
		prefix: "/v1/live",
		service: Service::Realtime,
		base: "/socket",
		headers: &[],
	},
	Prefix {
		prefix: "/functions/v1",
		service: Service::Functions,
		base: "",
		headers: &[],
	},
	Prefix {
		prefix: "/v1/fn",
		service: Service::Functions,
		base: "",
		headers: &[],
	},
	// Push, beside the database like auth. Its routes carry /push/v1 themselves, so nothing is
	// stripped.
	Prefix {
		prefix: "/push/v1",
		service: Service::Push,
		base: "/push/v1",
		headers: &[],
	},
	// Psyche, the AI gateway, beside the database like push. Its routes carry /ai/v1 themselves.
	Prefix {
		prefix: "/ai/v1",
		service: Service::Ai,
		base: "/ai/v1",
		headers: &[],
	},
];

/// Each new prefix and the old one it aliases. The open-path lists below are written once, in the
/// old vocabulary, and a path on a new prefix is read through `in_old_vocabulary`.
const PREFIX_ALIASES: &[(&str, &str)] = &[
	("/rest/v1", "/v1/data"),
	("/graphql/v1", "/v1/graph"),
	("/auth/v1", "/v1/identity"),
	("/storage/v1", "/v1/files"),
	("/realtime/v1/api/broadcast", "/v1/live/signal"),
	("/realtime/v1", "/v1/live"),
	("/functions/v1", "/v1/fn"),
];

/// A path on a new prefix, said with the old prefix it aliases. Any other path unchanged.
pub fn in_old_vocabulary(path: &str) -> String {
	for (old, renamed) in PREFIX_ALIASES {
		if let Some(rest) = path.strip_prefix(renamed)
			&& (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?'))
		{
			return format!("{old}{rest}");
		}
	}
	path.to_owned()
}

/// The header a key may arrive in under its new name (OWN-LAYOUT 2c); `apikey` is the old one.
/// The same key and the same check; the services behind the door read `apikey`.
pub const KEY_HEADER: &str = "snout-key";

pub fn service_for_path(path_and_query: &str) -> Option<Match> {
	let (path, query) = match path_and_query.split_once('?') {
		Some((path, query)) => (path, Some(query)),
		None => (path_and_query, None),
	};
	for entry in PREFIXES {
		let Some(rest) = path.strip_prefix(entry.prefix) else {
			continue;
		};
		if !(rest.is_empty() || rest.starts_with('/')) {
			continue;
		}
		let mut upstream = format!("{}{rest}", entry.base);
		if upstream.is_empty() {
			upstream.push('/');
		}
		if let Some(query) = query {
			upstream.push('?');
			upstream.push_str(query);
		}
		return Some(Match {
			service: entry.service,
			upstream_path: upstream,
			fixed_headers: entry.headers,
		});
	}
	None
}

/// Paths a browser reaches with no header of its own: the sign-in flow's redirects (links from a
/// mail client, an identity provider sending the browser back) and a presigned download, whose URL
/// is the credential. Signing in, signing up and recovering are NOT here: every client sends the
/// key with them, and with them open a rotated key still signed people in.
const OPEN_AUTH_PATHS: &[&str] = &[
	"/auth/v1/verify",
	"/auth/v1/authorize",
	"/auth/v1/callback",
	"/auth/v1/sso/saml/acs",
	"/auth/v1/sso/saml/metadata",
	// The same three endpoints under snout-auth's new names (OWN-LAYOUT 2e).
	"/auth/v1/confirm",
	"/auth/v1/provider/start",
	"/auth/v1/provider/return",
];

const OPEN_STORAGE_READS: &[&str] = &[
	"/storage/v1/object/public/",
	"/storage/v1/object/sign/",
	"/storage/v1/render/image/public/",
	"/storage/v1/render/image/sign/",
	// snout-storage's new route names (OWN-LAYOUT 2e), the same four endpoints.
	"/storage/v1/file/public/",
	"/storage/v1/file/signed/",
	"/storage/v1/image/public/",
	"/storage/v1/image/signed/",
];

const OPEN_STORAGE_UPLOADS: &[&str] = &[
	"/storage/v1/object/upload/sign/",
	"/storage/v1/file/upload/signed/",
];

fn path_only(path_and_query: &str) -> &str {
	path_and_query.split('?').next().unwrap_or("")
}

fn under(path: &str, prefix: &str) -> bool {
	path == prefix
		|| path
			.strip_prefix(prefix)
			.is_some_and(|rest| rest.starts_with('/'))
}

pub fn is_open_path(method: &str, path_and_query: &str) -> bool {
	let path = in_old_vocabulary(path_only(path_and_query));
	let path = path.as_str();
	if OPEN_AUTH_PATHS.iter().any(|open| under(path, open)) {
		return true;
	}
	// Minting a signed URL (POST) is authorised; redeeming one (GET, or PUT for an upload) is not.
	if method.eq_ignore_ascii_case("PUT") {
		return OPEN_STORAGE_UPLOADS
			.iter()
			.any(|open| path.starts_with(open));
	}
	let reading = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
	reading && OPEN_STORAGE_READS.iter().any(|open| path.starts_with(open))
}

/// The function a functions path names, by the runtime's own rule: letters, digits, hyphens and
/// underscores, so the name the door decides on is the name the runtime runs.
pub fn function_name(upstream_path: &str) -> Option<&str> {
	let first = path_only(upstream_path)
		.trim_start_matches('/')
		.split('/')
		.next()
		.unwrap_or("");
	let lead = first.bytes().next()?;
	let ok = lead.is_ascii_alphanumeric()
		&& first.len() <= 48
		&& first
			.bytes()
			.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
	ok.then_some(first)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
	Anon,
	ServiceRole,
}

/// The project's two keys, as hashes.
pub struct Keys {
	pub anon_hash: String,
	pub service_hash: String,
}

impl Keys {
	pub fn new(anon: &str, service: &str) -> Self {
		Keys {
			anon_hash: keys::key_hash(anon),
			service_hash: keys::key_hash(service),
		}
	}

	pub fn classify(&self, presented: Option<&str>) -> Option<Role> {
		let hash = keys::key_hash(presented?);
		if keys::constant_time_eq(&hash, &self.service_hash) {
			Some(Role::ServiceRole)
		} else if keys::constant_time_eq(&hash, &self.anon_hash) {
			Some(Role::Anon)
		} else {
			None
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
	pub status: u16,
	pub message: &'static str,
	pub hint: Option<&'static str>,
	pub code: &'static str,
}

impl Refusal {
	/// The body the door writes: PostgREST's field names, always a JSON object.
	pub fn body(&self) -> String {
		let mut body = serde_json::Map::new();
		body.insert("message".into(), self.message.into());
		if let Some(hint) = self.hint {
			body.insert("hint".into(), hint.into());
		}
		body.insert("code".into(), self.code.into());
		serde_json::Value::Object(body).to_string()
	}
}

pub const NOT_FOUND: Refusal = Refusal {
	status: 404,
	message: "There is nothing at this path.",
	hint: None,
	code: "not_found",
};

/// The stack's own health, answered by the gateway with no key: is every service behind it up.
pub const HEALTH_PATH: &str = "/health";

/// `GET` or `HEAD /health`, with or without a query.
pub fn is_health(method: &str, path_and_query: &str) -> bool {
	(method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD"))
		&& path_only(path_and_query) == HEALTH_PATH
}

/// One service the health answer asks: where its own health path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
	pub service: Service,
	pub path: &'static str,
}

/// The services `/health` asks: the five that always run, then push and the AI gateway when their
/// compose profile is on (`COMPOSE_PROFILES`), since a profile left out is not a service that is
/// down. GraphQL is the data API's, so it is asked through `rest`.
pub fn health_probes(profiles: &[String]) -> Vec<Probe> {
	let mut probes = vec![
		Probe {
			service: Service::Rest,
			path: "/",
		},
		Probe {
			service: Service::Auth,
			path: "/health",
		},
		Probe {
			service: Service::Storage,
			path: "/status",
		},
		Probe {
			service: Service::Realtime,
			path: "/",
		},
		Probe {
			service: Service::Functions,
			path: "/_snoutpod/health",
		},
	];
	let on = |name: &str| profiles.iter().any(|p| p == name);
	if on("push") {
		probes.push(Probe {
			service: Service::Push,
			path: "/health",
		});
	}
	if on("ai") {
		probes.push(Probe {
			service: Service::Ai,
			path: "/health",
		});
	}
	probes
}

/// A service is up when it answers below 500: a 401 or 404 is a server that is listening and
/// deciding, while no answer, a timeout or a 5xx (the data API before its schema is loaded) is not.
pub fn probe_up(status: Option<u16>) -> bool {
	status.is_some_and(|s| s < 500)
}

/// The health answer: 200 when every service asked is up, 503 otherwise, and which is which.
pub fn health_answer(results: &[(Service, bool)]) -> (u16, String) {
	let all_up = results.iter().all(|(_, up)| *up);
	let mut services = serde_json::Map::new();
	for (service, up) in results {
		services.insert(
			service.name().into(),
			if *up { "up" } else { "down" }.into(),
		);
	}
	let mut body = serde_json::Map::new();
	body.insert(
		"status".into(),
		if all_up { "ok" } else { "unavailable" }.into(),
	);
	body.insert("services".into(), serde_json::Value::Object(services));
	(
		if all_up { 200 } else { 503 },
		serde_json::Value::Object(body).to_string(),
	)
}

/// May this request pass? `open_functions` are the functions deployed to be called with no key
/// (a webhook's receiver).
pub fn authorise(
	method: &str,
	path_and_query: &str,
	matched: &Match,
	role: Option<Role>,
	open_functions: &[String],
) -> Result<Option<Role>, Refusal> {
	let open_function = matched.service == Service::Functions
		&& function_name(&matched.upstream_path)
			.is_some_and(|name| open_functions.iter().any(|open| open == name));
	if role.is_none() && !(is_open_path(method, path_and_query) || open_function) {
		// One sentence for "no key" and "a key we do not know", so a stranger cannot tell which.
		return Err(Refusal {
			status: 401,
			message: "No API key found in request, or the key is not one of this project's.",
			hint: Some("Send one of the project's keys as the `Snout-Key` header (or `apikey`)."),
			code: "no_api_key",
		});
	}
	Ok(role)
}

/// Whether a bearer token could be one of Psyche's callers: a Psyche key (`psy_` and 43 base64url
/// characters) or a JWT (the project's keys, or a signed-in user's token). Psyche checks it; this
/// only turns away what cannot be one.
pub fn psyche_token_shaped(authorization: Option<&str>) -> bool {
	let Some(token) = authorization
		.and_then(|v| {
			v.strip_prefix("Bearer ")
				.or_else(|| v.strip_prefix("bearer "))
		})
		.map(str::trim)
	else {
		return false;
	};
	let base64url = |part: &str| {
		!part.is_empty()
			&& part
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
	};
	if let Some(key) = token.strip_prefix("psy_") {
		return key.len() == 43 && base64url(key);
	}
	let parts: Vec<&str> = token.split('.').collect();
	parts.len() == 3 && parts.iter().all(|part| base64url(part))
}

/// The AI gateway authenticates its own callers: a Psyche key, a signed-in user's token or the
/// project's keys, all as the Bearer token, which is all an OpenAI client sends. So no project key
/// is asked for here, and a request with no credential of a possible shape is refused.
pub fn authorise_ai(
	role: Option<Role>,
	authorization: Option<&str>,
) -> Result<Option<Role>, Refusal> {
	if role.is_none() && !psyche_token_shaped(authorization) {
		return Err(Refusal {
			status: 401,
			message: "The AI gateway needs a credential.",
			hint: Some(
				"Send a Psyche key (psy_…), a signed-in user's token or the project's server key as `Authorization: Bearer <token>`.",
			),
			code: "no_api_key",
		});
	}
	Ok(role)
}

/// Hop-by-hop headers belong to one connection. `upgrade` is kept for a websocket.
const HOP_BY_HOP: &[&str] = &[
	"connection",
	"keep-alive",
	"proxy-authenticate",
	"proxy-authorization",
	"te",
	"trailer",
	"transfer-encoding",
];

/// Response headers that name the software rather than say what happened.
const HIDDEN_RESPONSE_HEADERS: &[&str] = &[
	"server",
	"x-powered-by",
	"via",
	"x-runtime",
	"x-version",
	"x-application-version",
];

pub const FUNCTIONS_DOOR_HEADER: &str = "x-snoutdata-door";
pub const REF_HEADER: &str = "x-snoutdata-ref";
/// The caller's address, said by the door and never by the client: the auth server keys its
/// per-caller rate limits by it.
pub const CLIENT_HEADER: &str = "x-snoutdata-client";

/// Every header a server, a library or a function might read as the caller's address. All are
/// dropped from what the client sent, and the door writes `x-forwarded-for` and `x-real-ip` itself
/// with the one address it determined: the auth server reads the FIRST `x-forwarded-for` entry for
/// its audit log, a session's address and the MFA same-address check, Realtime caps sockets by it,
/// storage reads `forwarded` for an upload's host, and the data API hands every header to SQL.
/// The same list as the hosted front door's `CLIENT_ADDRESS_HEADERS`.
pub const CLIENT_ADDRESS_HEADERS: &[&str] = &[
	"x-forwarded-for",
	"x-real-ip",
	"forwarded",
	"forwarded-for",
	"x-forwarded",
	"x-original-forwarded-for",
	"x-client-ip",
	"x-cluster-client-ip",
	"true-client-ip",
	"cf-connecting-ip",
	"cf-connecting-ipv6",
	"cf-pseudo-ipv4",
	"fastly-client-ip",
	"fly-client-ip",
	"x-appengine-user-ip",
	"x-azure-clientip",
	"x-azure-socketip",
];

/// The caller's address: the first entry of the header `GATEWAY_CLIENT_ADDRESS_HEADER` names, when
/// one is configured and the request carries it, else the socket peer. That header is trusted only
/// because the operator said a proxy of theirs writes it; a client can put anything in any header.
pub fn client_address(configured: Option<&str>, peer: std::net::IpAddr) -> String {
	configured
		.and_then(|value| value.split(',').next())
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map_or_else(|| peer.to_string(), str::to_owned)
}

pub struct Prepare<'a> {
	pub reference: &'a str,
	/// The schema GraphQL's endpoint function is in, as the database has it (`graphql_schema`).
	pub graphql_schema: &'a str,
	/// The name the shared servers are told: `<ref>.<domain>`.
	pub domain: &'a str,
	/// The caller's address.
	pub source: &'a str,
	/// `http` or `https`, as the public address says.
	pub scheme: &'a str,
	pub upgrade: bool,
	pub functions_door: Option<&'a str>,
}

/// The request's headers as the service behind the door should see them. Names are lowercase.
/// Returns the headers and the key as presented.
pub fn prepare_headers(
	incoming: &[(String, String)],
	path_and_query: &str,
	matched: &Match,
	options: &Prepare<'_>,
) -> (BTreeMap<String, String>, Option<String>) {
	let mut headers: BTreeMap<String, String> = BTreeMap::new();
	for (name, value) in incoming {
		let key = name.to_ascii_lowercase();
		if HOP_BY_HOP.contains(&key.as_str()) || (key == "upgrade" && !options.upgrade) {
			continue;
		}
		headers
			.entry(key)
			.and_modify(|held| {
				held.push_str(", ");
				held.push_str(value);
			})
			.or_insert_with(|| value.clone());
	}

	// The key from the query, for the realtime socket and an `<img>`, which cannot send headers.
	// `Snout-Key` is the new name of `apikey`: copied to it, since the services read `apikey`.
	let api_key = headers
		.get("apikey")
		.or_else(|| headers.get(KEY_HEADER))
		.cloned()
		.or_else(|| query_api_key(path_and_query));
	if let Some(key) = &api_key {
		headers.insert("apikey".into(), key.clone());
		headers.insert("x-api-key".into(), key.clone());
		// The load-bearing rewrite: the services choose a Postgres role from a bearer token, and a
		// signed-out client sends only `apikey`. A signed-in user's own token outranks the key.
		let has_bearer = headers.get("authorization").is_some_and(|value| {
			let value = value.trim_start();
			value.len() > 7
				&& value[..7].eq_ignore_ascii_case("bearer ")
				&& !value[7..].trim().is_empty()
		});
		if !has_bearer {
			headers.insert("authorization".into(), format!("Bearer {key}"));
		}
	}

	if options.upgrade {
		headers.insert("connection".into(), "Upgrade".into());
	}

	headers.insert(REF_HEADER.into(), options.reference.into());
	headers.insert("x-forwarded-proto".into(), options.scheme.into());
	// The caller's address is the door's to say, on every request: whatever the client wrote is
	// dropped, and the one address the door determined (`client_address`) is the only entry. It
	// used to extend the client's chain, which put the client's choice first.
	for name in CLIENT_ADDRESS_HEADERS {
		headers.remove(*name);
	}
	headers.insert("x-forwarded-for".into(), options.source.into());
	headers.insert("x-real-ip".into(), options.source.into());
	headers.insert(CLIENT_HEADER.into(), options.source.into());
	if let Some(host) = headers.get("host").cloned() {
		headers.insert("x-forwarded-host".into(), host);
	}
	// The auth server would build mail links against a forwarded host; its own public address is
	// the right one, so the header is not passed to it.
	if matched.service == Service::Auth {
		headers.remove("x-forwarded-host");
	}
	// A shared server is told whose request this is by the door, never by the client's `Host`.
	if matched.service.is_shared() {
		let canonical = format!("{}.{}", options.reference, options.domain);
		headers.insert("host".into(), canonical.clone());
		headers.insert("x-forwarded-host".into(), canonical);
	}
	for (name, value) in matched.fixed_headers {
		headers.insert((*name).into(), (*value).into());
	}
	// GraphQL's function is in the database's own schema: `snout_graph` in the new layout.
	if matched.service == Service::Graphql {
		headers.insert("content-profile".into(), options.graphql_schema.into());
	}
	// The proof a request came through the door, sent to the functions runtime only.
	headers.remove(FUNCTIONS_DOOR_HEADER);
	if matched.service == Service::Functions
		&& let Some(secret) = options.functions_door
	{
		headers.insert(FUNCTIONS_DOOR_HEADER.into(), secret.into());
	}
	(headers, api_key)
}

pub fn query_api_key(path_and_query: &str) -> Option<String> {
	let (_, query) = path_and_query.split_once('?')?;
	query.split('&').find_map(|pair| {
		let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
		(name == "apikey").then(|| {
			let spaced = value.replace('+', " ");
			percent_encoding::percent_decode_str(&spaced)
				.decode_utf8_lossy()
				.into_owned()
		})
	})
}

/// The path with `apikey` taken out of its query. The key may arrive in the query (a websocket
/// URL and an `<img src>` have nowhere else to put it) and becomes the header; it must not travel
/// on, because to the data API every unknown query parameter is a column filter, and the request
/// would fail as a malformed one. A websocket upgrade keeps it: the Realtime handshake reads it.
pub fn without_api_key(path_and_query: &str) -> String {
	let Some((path, query)) = path_and_query.split_once('?') else {
		return path_and_query.to_owned();
	};
	let kept: Vec<&str> = query
		.split('&')
		.filter(|pair| {
			!pair.is_empty()
				&& !pair
					.split('=')
					.next()
					.is_some_and(|name| name.eq_ignore_ascii_case("apikey"))
		})
		.collect();
	if kept.is_empty() {
		path.to_owned()
	} else {
		format!("{path}?{}", kept.join("&"))
	}
}

/// Whether a response header reaches the client: the ones that name the software do not.
pub fn visible_response_header(name: &str) -> Option<&str> {
	let lower = name.to_ascii_lowercase();
	(!HIDDEN_RESPONSE_HEADERS.contains(&lower.as_str())).then_some(name)
}

/// CORS on everything: a browser client's every call is cross-origin. The origin is echoed.
pub fn cors_headers(
	origin: Option<&str>,
	request_headers: Option<&str>,
) -> Vec<(&'static str, String)> {
	vec![
		("access-control-allow-origin", origin.unwrap_or("*").to_owned()),
		("access-control-allow-methods", "GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS".to_owned()),
		(
			"access-control-allow-headers",
			request_headers
				.unwrap_or("authorization, apikey, snout-key, x-api-key, x-client-info, content-type, accept, accept-profile, content-profile, prefer, range, x-upsert")
				.to_owned(),
		),
		("access-control-expose-headers", "content-range, content-length, content-encoding, etag, x-total-count".to_owned()),
		("access-control-max-age", "86400".to_owned()),
		("vary", "origin, access-control-request-headers".to_owned()),
	]
}

#[cfg(test)]
mod tests {
	use super::*;

	fn matched(path: &str) -> Match {
		service_for_path(path).expect("routed")
	}

	#[test]
	fn the_new_prefixes_route_as_the_old_ones_do() {
		for (old, new) in [
			("/rest/v1/todos?select=*", "/v1/data/todos?select=*"),
			("/rest/v1", "/v1/data"),
			("/graphql/v1", "/v1/graph"),
			(
				"/auth/v1/session?via=password",
				"/v1/identity/session?via=password",
			),
			("/realtime/v1/api/broadcast", "/v1/live/signal"),
			(
				"/realtime/v1/websocket?vsn=1.0.0",
				"/v1/live/websocket?vsn=1.0.0",
			),
			("/functions/v1/hello/x", "/v1/fn/hello/x"),
		] {
			let (o, n) = (matched(old), matched(new));
			assert_eq!(
				(o.service, &o.upstream_path),
				(n.service, &n.upstream_path),
				"{new}"
			);
			assert_eq!(o.fixed_headers, n.fixed_headers, "{new}");
			assert_eq!(in_old_vocabulary(new), old);
		}
		let files = matched("/v1/files/file/avatars/a.png");
		assert_eq!(files.service, Service::Storage);
		assert_eq!(files.upstream_path, "/file/avatars/a.png");
		assert_eq!(files.fixed_headers, &[("x-forwarded-prefix", "/v1/files")]);
		assert!(service_for_path("/v1/database").is_none());
		assert!(service_for_path("/v1/fnord").is_none());
		assert_eq!(in_old_vocabulary("/v1/fnord"), "/v1/fnord");
		// What is open is open under either name.
		for (method, path) in [
			("GET", "/v1/identity/verify?token=x"),
			("GET", "/v1/identity/confirm?token=x"),
			("GET", "/v1/identity/provider/return"),
			("GET", "/v1/files/object/public/a/b.png"),
			("GET", "/v1/files/file/public/a/b.png"),
			("HEAD", "/v1/files/image/signed/a/b.png"),
			("PUT", "/v1/files/file/upload/signed/a/b.png"),
			("PUT", "/storage/v1/object/upload/sign/a/b.png"),
		] {
			assert!(is_open_path(method, path), "{method} {path}");
		}
		for (method, path) in [
			("POST", "/v1/files/file/signed/a/b.png"),
			("GET", "/v1/files/file/a/b.png"),
			("GET", "/v1/data/todos"),
			("PUT", "/v1/files/file/a/b.png"),
		] {
			assert!(!is_open_path(method, path), "{method} {path}");
		}
	}

	#[test]
	fn graphql_is_sent_to_the_schema_the_database_has() {
		let incoming = vec![("content-profile".to_string(), "public".to_string())];
		for schema in GRAPHQL_SCHEMAS {
			let options = Prepare {
				reference: "abcdefghjkmnp",
				graphql_schema: schema,
				domain: "stack.internal",
				source: "10.0.0.9",
				scheme: "https",
				upgrade: false,
				functions_door: None,
			};
			for path in ["/graphql/v1", "/v1/graph"] {
				let (headers, _) = prepare_headers(&incoming, path, &matched(path), &options);
				assert_eq!(headers["content-profile"], schema, "{path}");
			}
			// Nothing else is told a GraphQL schema.
			let (headers, _) =
				prepare_headers(&incoming, "/v1/data/t", &matched("/v1/data/t"), &options);
			assert_eq!(headers["content-profile"], "public");
		}
		assert_eq!(graphql_schema(None), Ok("graphql_public"));
		assert_eq!(graphql_schema(Some("snout_graph")), Ok("snout_graph"));
		assert!(graphql_schema(Some("public")).is_err());
	}

	#[test]
	fn a_key_under_its_new_name_is_the_same_key() {
		let headers = prepare(&[("Snout-Key", "anon-key")], "/v1/data/todos", false);
		assert_eq!(headers["apikey"], "anon-key");
		assert_eq!(headers["authorization"], "Bearer anon-key");
		// Both sent: `apikey` is the one read, as before.
		let headers = prepare(
			&[("apikey", "old"), ("snout-key", "new")],
			"/rest/v1/todos",
			false,
		);
		assert_eq!(headers["apikey"], "old");
		assert!(cors_headers(None, None)[2].1.contains("snout-key"));
	}

	#[test]
	fn the_five_prefixes_route_and_rebase() {
		assert_eq!(
			matched("/rest/v1/todos?select=*").upstream_path,
			"/todos?select=*"
		);
		assert_eq!(matched("/rest/v1").upstream_path, "/");
		let graphql = matched("/graphql/v1");
		assert_eq!(graphql.service, Service::Graphql);
		assert_eq!(graphql.upstream_path, "/rpc/graphql");
		assert_eq!(
			matched("/auth/v1/token?grant_type=password").upstream_path,
			"/token?grant_type=password"
		);
		assert_eq!(
			matched("/storage/v1/object/public/a/b.png").service,
			Service::Storage
		);
		assert_eq!(
			matched("/realtime/v1/websocket?vsn=1.0.0").upstream_path,
			"/socket/websocket?vsn=1.0.0"
		);
		assert_eq!(
			matched("/realtime/v1/api/broadcast").upstream_path,
			"/api/broadcast"
		);
		assert_eq!(matched("/functions/v1/hello/x").upstream_path, "/hello/x");
		let push = matched("/push/v1/send");
		assert_eq!(push.service, Service::Push);
		assert_eq!(push.upstream_path, "/push/v1/send");
		assert_eq!(
			matched("/push/v1/devices/abc").upstream_path,
			"/push/v1/devices/abc"
		);
	}

	#[test]
	fn nothing_else_routes() {
		assert!(service_for_path("/").is_none());
		assert!(service_for_path("/restv1").is_none());
		assert!(service_for_path("/rest/v10").is_none());
		assert!(service_for_path("/pushy/v1").is_none());
		let ai = matched("/ai/v1/chat/completions");
		assert_eq!(ai.service, Service::Ai);
		assert_eq!(ai.upstream_path, "/ai/v1/chat/completions");
		assert!(service_for_path("/aim/v1").is_none());
		assert!(
			service_for_path("/pg/tables").is_none(),
			"the schema API is not served"
		);
		// The realtime tenant API is under /api, and only broadcast is routed there.
		assert_eq!(
			matched("/realtime/v1/api/tenants").upstream_path,
			"/socket/api/tenants"
		);
	}

	#[test]
	fn open_paths_are_the_sign_in_flow_and_presigned_reads() {
		assert!(!is_open_path("POST", "/auth/v1/token?grant_type=password"));
		assert!(!is_open_path("POST", "/auth/v1/signup"));
		assert!(!is_open_path("POST", "/auth/v1/recover"));
		assert!(is_open_path("GET", "/auth/v1/verify?token=x"));
		assert!(!is_open_path("GET", "/auth/v1/user"));
		assert!(!is_open_path("POST", "/auth/v1/tokenx"));
		assert!(is_open_path("GET", "/storage/v1/object/sign/b/k?token=t"));
		assert!(is_open_path(
			"PUT",
			"/storage/v1/object/upload/sign/b/k?token=t"
		));
		assert!(!is_open_path("POST", "/storage/v1/object/upload/sign/b/k"));
		assert!(!is_open_path("PUT", "/storage/v1/object/b/k"));
		assert!(
			!is_open_path("POST", "/storage/v1/object/sign/b/k"),
			"minting a signed URL needs a key"
		);
		assert!(!is_open_path("GET", "/storage/v1/object/b/k"));
	}

	#[test]
	fn the_ai_gateway_takes_its_own_callers_and_turns_away_what_cannot_be_one() {
		let key = format!("Bearer psy_{}", "a".repeat(43));
		assert!(authorise_ai(None, Some(&key)).is_ok());
		assert!(
			authorise_ai(None, Some("Bearer aaa.bbb.ccc")).is_ok(),
			"a user's token"
		);
		assert!(
			authorise_ai(Some(Role::Anon), None).is_ok(),
			"a project key; Psyche refuses anon itself"
		);
		for bad in [
			None,
			Some("Bearer "),
			Some("Bearer psy_short"),
			Some("Basic dXNlcjpwYXNz"),
			Some("Bearer not a token"),
			Some("Bearer a.b"),
		] {
			assert_eq!(authorise_ai(None, bad).unwrap_err().status, 401, "{bad:?}");
		}
	}

	#[test]
	fn a_request_without_a_known_key_is_refused_unless_open() {
		let keys = Keys::new("anon-key", "service-key");
		assert_eq!(keys.classify(Some("anon-key")), Some(Role::Anon));
		assert_eq!(keys.classify(Some("service-key")), Some(Role::ServiceRole));
		assert_eq!(keys.classify(Some("other")), None);
		assert_eq!(keys.classify(None), None);

		let rest = matched("/rest/v1/todos");
		assert_eq!(
			authorise("GET", "/rest/v1/todos", &rest, None, &[])
				.unwrap_err()
				.status,
			401
		);
		assert!(authorise("GET", "/rest/v1/todos", &rest, Some(Role::Anon), &[]).is_ok());

		let hook = matched("/functions/v1/stripe-hook");
		assert!(
			authorise(
				"POST",
				"/functions/v1/stripe-hook",
				&hook,
				None,
				&["stripe-hook".into()]
			)
			.is_ok()
		);
		assert!(
			authorise(
				"POST",
				"/functions/v1/stripe-hook",
				&hook,
				None,
				&["other".into()]
			)
			.is_err()
		);
		let sneaky = matched("/functions/v1/stripe-hook.x/y");
		assert!(
			authorise(
				"POST",
				"/functions/v1/stripe-hook.x/y",
				&sneaky,
				None,
				&["stripe-hook".into()]
			)
			.is_err()
		);
	}

	fn prepare(incoming: &[(&str, &str)], path: &str, upgrade: bool) -> BTreeMap<String, String> {
		let incoming: Vec<(String, String)> = incoming
			.iter()
			.map(|(n, v)| ((*n).into(), (*v).into()))
			.collect();
		let options = Prepare {
			reference: "abcdefghjkmnp",
			graphql_schema: "graphql_public",
			domain: "stack.internal",
			source: "10.0.0.9",
			scheme: "https",
			upgrade,
			functions_door: Some("door"),
		};
		prepare_headers(&incoming, path, &matched(path), &options).0
	}

	#[test]
	fn the_key_becomes_a_bearer_only_when_there_is_none() {
		let headers = prepare(&[("apikey", "anon-key")], "/rest/v1/todos", false);
		assert_eq!(headers["authorization"], "Bearer anon-key");
		assert_eq!(headers["x-api-key"], "anon-key");
		let signed_in = prepare(
			&[("apikey", "anon-key"), ("Authorization", "Bearer user-jwt")],
			"/rest/v1/todos",
			false,
		);
		assert_eq!(signed_in["authorization"], "Bearer user-jwt");
		let query = prepare(
			&[],
			"/realtime/v1/websocket?apikey=anon%2Dkey&vsn=1.0.0",
			true,
		);
		assert_eq!(query["apikey"], "anon-key");
		assert_eq!(query["connection"], "Upgrade");
	}

	#[test]
	fn the_shared_servers_are_told_the_project_by_the_door() {
		let storage = prepare(
			&[("host", "evil.example.com"), ("apikey", "k")],
			"/storage/v1/bucket",
			false,
		);
		assert_eq!(storage["host"], "abcdefghjkmnp.stack.internal");
		assert_eq!(storage["x-forwarded-host"], "abcdefghjkmnp.stack.internal");
		assert_eq!(storage["x-forwarded-prefix"], "/storage/v1");
		let auth = prepare(
			&[
				("host", "api.example.com"),
				("apikey", "k"),
				("x-api-version", "2024-01-01"),
			],
			"/auth/v1/user",
			false,
		);
		assert!(!auth.contains_key("x-forwarded-host"));
		assert_eq!(auth["host"], "api.example.com");
		assert_eq!(
			auth["x-api-version"], "2024-01-01",
			"passed through as sent"
		);
	}

	#[test]
	fn the_door_secret_goes_to_functions_only_and_a_client_cannot_forge_it() {
		let functions = prepare(
			&[("x-snoutdata-door", "forged"), ("apikey", "k")],
			"/functions/v1/hello",
			false,
		);
		assert_eq!(functions["x-snoutdata-door"], "door");
		let rest = prepare(
			&[("x-snoutdata-door", "forged"), ("apikey", "k")],
			"/rest/v1/t",
			false,
		);
		assert!(!rest.contains_key("x-snoutdata-door"));
	}

	#[test]
	fn the_caller_address_is_the_doors_not_the_clients() {
		let headers = prepare(
			&[
				("x-forwarded-for", "1.2.3.4"),
				("x-snoutdata-client", "1.2.3.4"),
				("apikey", "k"),
			],
			"/auth/v1/token",
			false,
		);
		assert_eq!(headers["x-snoutdata-client"], "10.0.0.9");
		assert_eq!(headers["x-forwarded-for"], "10.0.0.9");
	}

	#[test]
	fn every_address_a_client_writes_is_replaced_with_the_doors() {
		let spoofed: Vec<(&str, &str)> = CLIENT_ADDRESS_HEADERS
			.iter()
			.map(|name| (*name, "1.2.3.4"))
			.chain([
				("Forwarded", "for=1.2.3.4;proto=http;host=evil.example"),
				("X-Real-IP", "1.2.3.4"),
				("apikey", "k"),
			])
			.collect();
		for path in [
			"/auth/v1/token",
			"/rest/v1/t",
			"/storage/v1/object/b/o",
			"/functions/v1/hello",
		] {
			let headers = prepare(&spoofed, path, false);
			assert_eq!(headers["x-forwarded-for"], "10.0.0.9", "{path}");
			assert_eq!(headers["x-real-ip"], "10.0.0.9", "{path}");
			for name in CLIENT_ADDRESS_HEADERS
				.iter()
				.filter(|n| **n != "x-forwarded-for" && **n != "x-real-ip")
			{
				assert!(!headers.contains_key(*name), "{path}: {name}");
			}
		}
	}

	#[test]
	fn the_configured_client_address_header_is_believed_and_nothing_else_is() {
		let peer: std::net::IpAddr = "172.18.0.5".parse().unwrap();
		// GATEWAY_CLIENT_ADDRESS_HEADER set, and the operator's proxy wrote it.
		assert_eq!(client_address(Some("203.0.113.7"), peer), "203.0.113.7");
		assert_eq!(
			client_address(Some(" 203.0.113.7 , 10.0.0.1"), peer),
			"203.0.113.7"
		);
		// Set but absent or empty on this request, or not configured at all: the peer.
		assert_eq!(client_address(Some(""), peer), "172.18.0.5");
		assert_eq!(client_address(None, peer), "172.18.0.5");
	}

	#[test]
	fn graphql_names_its_schema_whatever_the_client_says() {
		let headers = prepare(
			&[("content-profile", "public"), ("apikey", "k")],
			"/graphql/v1",
			false,
		);
		assert_eq!(headers["content-profile"], "graphql_public");
	}

	#[test]
	fn the_key_never_travels_on_in_the_query() {
		assert_eq!(
			without_api_key("/compat_notes?select=id&apikey=k&limit=1"),
			"/compat_notes?select=id&limit=1"
		);
		assert_eq!(without_api_key("/t?APIKEY=k"), "/t");
		assert_eq!(without_api_key("/t?apikeys=1"), "/t?apikeys=1");
		assert_eq!(without_api_key("/t"), "/t");
	}

	#[test]
	fn response_headers_that_name_software_are_dropped() {
		assert_eq!(visible_response_header("Server"), None);
		assert_eq!(
			visible_response_header("x-api-version"),
			Some("x-api-version")
		);
		assert_eq!(
			visible_response_header("content-range"),
			Some("content-range")
		);
	}

	#[test]
	fn a_refusal_is_a_json_object() {
		let body: serde_json::Value = serde_json::from_str(&NOT_FOUND.body()).unwrap();
		assert_eq!(body["code"], "not_found");
	}

	#[test]
	fn health_is_the_gateways_own_path() {
		assert!(is_health("GET", "/health"));
		assert!(is_health("head", "/health?verbose"));
		assert!(!is_health("POST", "/health"));
		assert!(!is_health("GET", "/health/x"));
		assert!(!is_health("GET", "/healthz"));
		// No service prefix is shadowed: every service's own health is under its prefix.
		assert!(service_for_path("/health").is_none());
	}

	#[test]
	fn health_asks_the_optional_services_only_when_their_profile_is_on() {
		let names = |profiles: &[&str]| -> Vec<&'static str> {
			let profiles: Vec<String> = profiles.iter().map(|p| (*p).to_owned()).collect();
			health_probes(&profiles)
				.iter()
				.map(|p| p.service.name())
				.collect()
		};
		assert_eq!(
			names(&[]),
			["rest", "auth", "storage", "realtime", "functions"]
		);
		assert_eq!(
			names(&["objects", "images", "push", "ai"]),
			[
				"rest",
				"auth",
				"storage",
				"realtime",
				"functions",
				"push",
				"ai"
			]
		);
		assert_eq!(names(&["ai"]).last(), Some(&"ai"));
	}

	#[test]
	fn a_service_is_up_when_it_answers_below_500() {
		assert!(probe_up(Some(200)));
		assert!(probe_up(Some(401)));
		assert!(probe_up(Some(404)));
		assert!(!probe_up(Some(503)));
		assert!(!probe_up(None));
	}

	#[test]
	fn health_is_503_while_any_service_is_down() {
		let (status, body) = health_answer(&[(Service::Rest, true), (Service::Auth, true)]);
		assert_eq!(status, 200);
		assert_eq!(
			body,
			r#"{"status":"ok","services":{"rest":"up","auth":"up"}}"#
		);
		let (status, body) = health_answer(&[(Service::Rest, false), (Service::Auth, true)]);
		assert_eq!(status, 503);
		assert_eq!(
			body,
			r#"{"status":"unavailable","services":{"rest":"down","auth":"up"}}"#
		);
	}
}
