# Setup funnel queries

Anonymous statistics (`src-tauri/src/usage.rs`, public description in `PRIVACY.md`) answer two
questions about first-time setup: who needed a model download, and who ended up dictating. The
events below exist from the version after 1.26.0; older versions sent none of them, so a missing
download event on an older version says nothing about whether the install was new.

| Event | When | Properties |
|---|---|---|
| `setup_baseline` | First launch of each version, once per install | `install_context` (`fresh` / `upgrade` / `unknown`), `previous_version` (upgrades with a known version), `model_state` (`ready` / `needs_download` / `needs_key` / `unknown`), `engine` |
| `model_download_started` | A download starts: a click, or the setup guide itself (`trigger` = `automatic`, versions after 1.28.0) | `model`, `trigger` |
| `model_download` | That download ends, once | `result` (`ok` / `error` / `cancelled`) and the diagnostics in `download_diag.rs` |
| `first_success` | First dictation that works on a version; up to 1.30.0 a recording without any text counted too | `engine` |
| `first_dictation` | The very first dictation of the install, whatever its result | `result` (`ok` / `error`, and `empty` after 1.30.0: no text, such as a muted microphone), `engine` |
| `daily_usage` | Each finished day | `dictations`, `failures`, ... (`app_version` is the version that ran that day) |
| `app_active` | Each day the app runs, sent that day | `date` |

Up to 1.29.3 events were only uploaded a minute after launch and then hourly, so an install that quit
within the hour and never came back looks stuck at its first minute. Later versions upload
`model_download`, `first_dictation`, `first_success` and `onboarding_completed` as they happen, along
with everything queued before them. Versions after 1.30.0 also upload on `model_download_started` and
when the privacy page is passed, so quitting during the first download shows up. Don't compare setup completion across that change.

After 1.28.0 `onboarding_completed` is sent when the guide is finished, or skipped a second time.
Skipping it before dictation can work only postpones it to the next launch, so for those versions
the event is no longer sent on that first skip.

Every event's `app_version` is the version that recorded it, not the one that uploaded it. An install
with no `setup_baseline` for a version had statistics off at that version's first launch (or ran it
before this event existed); it is reported as `no_baseline`, never guessed.

## One row per install context and starting state

Run in PostHog → SQL. Set the version in the `WHERE` line. Each install counts once per row; `attempts`
counts every download it started.

```sql
SELECT
  if(has_baseline, context, 'no_baseline') AS install_context,
  if(has_baseline, state, 'unknown') AS model_state,
  count() AS installs,
  countIf(dictations > 0) AS installs_dictating,
  countIf(starts = 0) AS never_started,
  countIf(starts > 0) AS started,
  countIf(ok > 0) AS downloaded,
  countIf(starts > 0 AND ok = 0 AND failed > 0) AS failed_only,
  countIf(starts > 0 AND ok = 0 AND failed = 0 AND cancelled > 0) AS cancelled_only,
  countIf(starts > ends) AS started_without_result,
  countIf(succeeded) AS first_success,
  countIf(succeeded AND ok > 0 AND success_at > downloaded_at) AS success_after_download,
  sum(starts) AS attempts
FROM (
  SELECT
    distinct_id,
    countIf(event = 'setup_baseline') > 0 AS has_baseline,
    argMinIf(properties.install_context, timestamp, event = 'setup_baseline') AS context,
    argMinIf(properties.model_state, timestamp, event = 'setup_baseline') AS state,
    countIf(event = 'model_download_started') AS starts,
    countIf(event = 'model_download') AS ends,
    countIf(event = 'model_download' AND properties.result = 'ok') AS ok,
    countIf(event = 'model_download' AND properties.result = 'error') AS failed,
    countIf(event = 'model_download' AND properties.result = 'cancelled') AS cancelled,
    minIf(timestamp, event = 'model_download' AND properties.result = 'ok') AS downloaded_at,
    countIf(event = 'first_success') > 0 AS succeeded,
    minIf(timestamp, event = 'first_success') AS success_at,
    sumIf(toInt(properties.dictations), event = 'daily_usage') AS dictations
  FROM events
  WHERE properties.app_version = '1.26.1'
    AND event IN ('setup_baseline', 'model_download_started', 'model_download', 'first_success', 'daily_usage')
    AND timestamp > now() - INTERVAL 60 DAY
  GROUP BY distinct_id
)
GROUP BY install_context, model_state
ORDER BY installs DESC
```

How to read it:

- **New installs that needed a model**: the `fresh` / `needs_download` row. Its funnel is `installs`
  → `started` → `downloaded` → `success_after_download`. The ones that fell out are `never_started`,
  `failed_only`, `cancelled_only` and `started_without_result` (a start with no matching end: the app
  quit or crashed mid-download). These can overlap with each other when an install tried several
  times.
- **Updates that needed a new model**: the `upgrade` / `needs_download` row, read the same way.
- **Updates that already had their model**: `upgrade` / `ready`. They belong in the dictation count
  (`installs_dictating`), not in any download denominator.
- **Unknown starting point**: `unknown` and `no_baseline` rows, kept apart.
- `installs_dictating` comes from `daily_usage`, which is sent the day after, so the current day is
  missing from it.
- To count installs that ran on a day, including the current day and an install's last day, count
  distinct `distinct_id` of `app_active` by `properties.date` (versions after 1.26.1).

## Where installs are

Versions after 1.28.0 send `time_zone` (an IANA name such as `Asia/Shanghai`, or `unknown`) on every
event. It is the computer's setting when the event is uploaded, not a location. Windows can report
`Asia/Shanghai` for Hong Kong too, so read that zone as mainland China or Hong Kong there. Older
versions only hint at it, through `prefer_cn` on `model_download` and `app_update`.

```sql
SELECT
  zone,
  count() AS installs,
  countIf(dictations > 0) AS installs_dictating
FROM (
  SELECT
    distinct_id,
    argMax(properties.time_zone, timestamp) AS zone,
    sumIf(toInt(properties.dictations), event = 'daily_usage') AS dictations
  FROM events
  WHERE properties.time_zone IS NOT NULL
    AND timestamp > now() - INTERVAL 60 DAY
  GROUP BY distinct_id
)
GROUP BY zone
ORDER BY installs DESC
```
