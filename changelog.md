# Changelog

## Unreleased

### Chrome session

- Dashboard commands can read the Roblox session from the resident Chrome that
  fabcli, sfabcli, mixamocli and spliceclaw share: a Chrome started with
  `--remote-debugging-port` and its own `--user-data-dir`. robcli lists tabs at
  `/json/list` on `ROBCLI_CDP` or `http://127.0.0.1:9223` (loopback `http://`
  only), asks one tab for the `https://www.roblox.com/` cookies with
  `Network.getCookies`, and saves nothing. No Chrome cookie file is opened or
  copied, and Chrome's App-Bound Encryption is left alone.
- New global `--browser auto|chrome|firefox` (Dashboard only). `auto`, the
  default, reads Chrome and moves on to Firefox only when nothing answers on the
  DevTools port (`chrome_unavailable`). A missing or ambiguous session in Chrome
  stops instead, so the account never switches silently. `--profile` still
  implies Firefox; `--browser chrome --profile` fails offline
  (`browser_profile_conflict`).
- New `rob auth open --live` opens `https://www.roblox.com/login` in the resident
  Chrome for a manual sign-in (like `fab login`). It reads no cookie and sends no
  Roblox request; `rob plan` counts one browser page load.
- Successful Dashboard envelopes report `browser: "chrome"|"firefox"`; `profile`
  is `null` for Chrome. `rob plan` labels session routes `browser-session`
  instead of `firefox-session`.
- Anonymous public commands reject `--browser` as they reject `--profile`.
- `rob doctor` adds `chromeDevToolsListening` (a loopback TCP connect only) and
  `chromeDevToolsSessionOpened: false`.

### Fixes

Fixes the 7 issues open against 0.9.0 (#55-#61). No request budget is raised
and no request, retry or fan-out is added for validation.

- `rob report` renders saved `charts games` envelopes again. The render-time
  check no longer requires a top-level `universeId` that the command never
  emits; chart rows get the same per-row checks as `rob compare` (signed 64-bit
  Universe IDs, no duplicates, no verified global rank), so the two commands
  accept the same snapshots. (#55)
- `rob compare` validates both `games get` Universe IDs as `1..=i64::MAX`, the
  bound `report` already applied. (#56)
- `rob plan` counts the Place resolution once: `placeResolutionExtraAttempts`
  is a breakdown of `maximumDirectApiAttempts` and is no longer added again to
  `maximumSharedReservations`. (#57)
- The live guard never unlinks `live.guard`. Dropping a guard only releases the
  kernel lock, so a run that locks the file during another guard's teardown can
  no longer be joined by a third run locking a new inode. (#58)
- Chart `creatorId`, music `albumArtAssetId` and pass/product
  `iconImageAssetId` must be `1..=i64::MAX` when present. (#59)
- Chart and music row fields are projected with their published scalar types
  (`creatorName`, `creatorType`, `artist`, `album` as text; `minimumAge`,
  `rank`, `previousRank`, counts and durations as non-negative integers)
  instead of being copied verbatim. (#60)
- Experience collection `rootPlaceId` and API-key `ownerId` must be
  `1..=i64::MAX` when present. (#61)

## 0.9.0

Fixes the 25 issues open against 0.8.1. No command is removed and no request
budget is raised; every existing gate, allowlist and no-retry rule is unchanged.

### Responses are validated against the published contracts

- Accept the documented implicit zero exponent on Creator Store
  `purchasePrice.quantity` (`{ "significand": 17 }`), and keep explicit zero,
  positive and negative exponents unchanged.
- Reject a Creator Store search result whose present `assetTypeId` contradicts
  the requested `searchCategoryType`. A nullable `assetTypeId` stays unknown.
- Reject a creator-filtered Creator Store or avatar catalog page whose returned
  creator is a different ID, the opposite namespace, or missing.
- Validate every present nested Creator Store (`meshId`, `textureId`, preview
  Asset IDs, creator IDs) and avatar (`creatorTargetId`, `bundledItems[].id`) ID
  as a positive signed 64-bit value in its own namespace.
- Validate the authenticated-user, Group and Role IDs as `1..=i64::MAX`, keeping
  the documented Guest role ID/rank 0. An out-of-range identity is never reported
  as verified or used for an owner check.
- Echo no configuration value with the wrong published type: scalars, the
  documented `int32` enums (`playableDevices`, `audiences`, `genre`, avatar
  settings), and `int64` prices are validated, and the documented nullable
  `fiatBasePriceId`/`demoModeChangeableAfter` stay null.
- Validate `games get` and `games passes` creator IDs as positive signed 64-bit
  values with an explicit `User`/`Group` namespace. A malformed creator stops
  before the votes request.
- Read continuation from the route that owns it: `games passes` uses
  `nextPageToken` only and `games products` uses `nextPageCursor` only.
- Reject an experience collection page larger than the requested `limit`, a
  duplicate Universe ID within or across pages, and a row whose returned
  `creatorType`/`creatorTargetId` contradicts the selected User/Group collection.

### Credentials and local state

- Send the anonymous `develop.roblox.com/v1/universes/{id}` owner check without
  the Firefox session cookie. The authenticated-user and configuration reads stay
  session-backed.
- Keep the live guard exclusive for its whole lifetime with an OS-level lock on an
  open handle, not on the `live.lock` pathname. Renaming, unlinking or replacing
  that pathname no longer admits a second live process, and an old guard deletes
  only a pathname that still holds its own `pid nonce` marker.
- Accept only the exact IPv4 loopback address for the owned WebDriver listener. A
  wildcard `0.0.0.0` bind stops as `driver_endpoint_unverified` before any cookie.

### Local preflight order and reporting

- Reject a whitespace-only analytics chart title offline, before traffic state,
  Firefox/profile/cookie access, identity requests, driver startup or output
  reservation. A valid nonblank Unicode title keeps its content.
- Reserve the CSV destination after the explicit live/browser-consent gates but
  before traffic state, credentials, identity requests or browser startup.
- Recheck the bounded Dashboard query contract in every chart-script phase: no
  unknown key, no duplicate key, and `annotation` absent or exactly `Benchmark`.
- Report `browserPageLoads: 2` for a non-interactive analytics export (seed plus
  analytics) and expose `maximumSharedReservations`, which is 5 for both modes.
- Keep the invoked command and the structural parse failure class in a parse
  error (`missing required argument`, `unknown argument`, `invalid subcommand`,
  `invalid value`, `conflicting arguments`, ...) while still never echoing a
  supplied argument value.
- Neutralize non-printing C0/C1 control characters in report Markdown and CSV
  cells before escaping, so an ESC/BEL sequence cannot survive into a file and a
  leading control character cannot hide a spreadsheet-formula prefix.
- Select the snapshot's typed ID namespace from the saved `command`
  (`passId`/`productId`), reject a wrong, both-present or missing ID field, and
  bound Universe, Pass, Product and Store asset IDs to `1..=i64::MAX`.
- Accept only explicitly supported snapshot schema versions for `compare` and
  `report`; an unknown or future `cliVersion` fails before output creation.

### Machine-readable schema

- Report the public creation filter as `wireValue: 2` instead of the undocumented
  `Public` enum name.
- Report command-specific output page limits. `games badges` advertises the
  published 10/25/50/100 sizes; the chart, music, pass and product families stay
  at 30.
- Advertise the shipped `macos-x86_64` archive in `rob schema` and in the approved
  release-target matrix, and drop the stale README note that the Intel archive is
  still pending.

Approved archive matrix: Windows x86_64 (`.zip`), Linux x86_64 (`.tar.gz`),
macOS aarch64 (`.tar.gz`), macOS x86_64 (`.tar.gz`).

## 0.8.1

Distribution-only patch. No CLI behavior, command surface, API contract, or
credential handling changed; the crate contents differ only in the version,
this changelog, and the release-archive docs.

- Document installing through Rokit, so a Roblox project can pin `rob` next to
  `rojo` and `stylua` instead of requiring Rust 1.99 and a native C toolchain.
- Add a `macos-x86_64` archive. Rokit validates the operating system of a
  downloaded binary but not its architecture, so an Intel Mac previously
  installed the aarch64 build, reported success, and then could not execute.
- Write the `.sha256` sidecar with an explicit newline. Text mode emitted CRLF
  on Windows, which broke `sha256sum -c`.
- Report the target name for an unapproved archive target, instead of a raw
  `KeyError` repr.
- Package only the assets a release does not already contain, and take the
  packager from the dispatch commit rather than the release tag. A tag that
  predates the packaging script otherwise fails before building anything.

Approved archive matrix: Windows x86_64 (`.zip`), Linux x86_64 (`.tar.gz`),
macOS aarch64 (`.tar.gz`), macOS x86_64 (`.tar.gz`).

## 0.8.0

- Send `games thumbnails --count` as the published `countPerUniverse` query, and
  require that key in the anonymous request allowlist.
- Report a conservative maximum of five direct attempts for `apikey list --all`,
  including with `--allow-csrf-handshake`. A one-page listing stays at two or three.
- Accept the documented `isContentRestricted` game rows that carry an empty name,
  preserving the flag instead of inventing a name or rejecting the response.
- Accept the documented nullable Creator Store `asset.name` and keep it null.
- Return exit code 3 with `httpStatus: 403` for a CSRF 403, including after the one
  permitted replay. Exit code 2 stays reserved for refusals before a request.
- Send `accessFilter` as the published `int32` enum value `2` (public) on both
  creation routes instead of the undocumented enum name `Public`.
- Accept the documented nullable votes array. A null vote wrapper keeps the game
  snapshot and leaves the vote totals null; a non-null array still needs exactly
  one matching row.

## 0.7.0

- Compare saved JSON snapshots offline, and render one success envelope as
  Markdown or CSV without fetching Roblox.
- Read one anonymous game icon, one page of thumbnails, and one page of public
  badges. Thumbnail image IDs stay distinct from the Universe ID.
- Read one avatar bundle's typed child IDs. Unknown item types stay unsupported.
- Add offline `doctor` and `plan`. The plan counts requests and does not send them.
- Build release archives and SHA-256 checksums for Windows x86_64, Linux x86_64,
  and macOS aarch64. A checksum is not a publisher signature.
- Keep Dashboard resource IDs inside the signed 64-bit range.
- Return exit code 3 for anonymous HTTP refusals, including 429 and 5xx, with no
  retry and no credential fallback.
- Send the fixed public query from `groups list`.
- Return exit code 1 when JSON stdout cannot be written, including argument errors.
- Prove the loopback driver owns its port before a session cookie is sent.
- Look up the interactive CSV session cookie from the cookie list. This does not
  claim that a live CSV export succeeded.

## 0.6.1

- Adopt the framed, transparent-background project icon and display it in the
  README; include the icon in the crate archive.
- No command, authentication, networking or traffic-limit behavior changes.

## 0.6.0

First public release. Package: `robcli`. Executable: `rob`.

- Anonymous public profile/community search, metadata, public roles/memberships
  and creations.
- Public game charts, Music Top 100, experience snapshots/votes, published Top
  Songs, passes and developer-product metadata.
- Anonymous Creator Store asset and avatar Marketplace searches, typed IDs and
  offline page links.
- Firefox-session Dashboard identity, groups, owned experiences/settings and
  key metadata; separately gated personal API-key issuance.
- JSON envelopes, offline command discovery and shared conservative traffic
  limits, without automatic retries or credential fallback.
- Dual license: MIT OR Apache-2.0.

Known limitations: browser CSV export remains experimental/blocked, key issuance
has not been verified end to end, and public metadata never grants asset rights,
ownership or management permissions. See [validation scope](docs/verification.md).
