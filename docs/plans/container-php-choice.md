# Choosing the PHP of a container build

Status: **idea, follow-up** of [container-builds](container-builds.md) ("CB"), after it is released. Not started; verify the facts again before planning it in detail.

## TL;DR

- **`apvm build wp-rocket pr:12 --container --php 8.4`** builds with that PHP instead of that plugin's own lowest one. Node.js: `php: '8.4'`.
- Only for container builds: apvm never manages the PHP of the machine.
- Each chosen PHP has its own cache entries, because the zip differs (CB F1). Disk: 37 to 63 MB more per PHP version used, as all share one base image (CB §3.3).

## What it adds

- `--php <X.Y>` for `apvm build` and `apvm wp install`, `php` in the npm package's options. Accepted: the versions CB has images for (7.4, 8.0–8.5).
- `--php` does not switch to a container by itself: without `--container` or `container true` it is refused (`--php chooses the PHP of a container build: add --container`), so it never hides where a build runs.
- Lower than the plugin's `Requires PHP` at that commit: refused, naming both versions. With a release download: a warning that it has no effect.
- `Container: PHP 8.4` also for a cache hit, as the key then names it. `Source` and run log lines name it too.
- The texts of CB §2.2 stay true: T3 still names the lowest PHP; T10 the cost of the chosen one.
- No default PHP in the config: a fixed PHP for all plugins defeats "lowest compatible".

## Cache

- `--php X.Y` is stored as `<version>+apvm-php<X.Y>`; without `--php` CB's `<version>+apvm-container` stays and means "the plugin's lowest PHP" (CB §3.7). CB already refuses versions with `+apvm-` in them, so no migration and no clash.
- `--php 7.4` and no `--php` are two entries even when 7.4 is the plugin's lowest: the lookup then never needs the header before the clone. Cost: at most one extra build and a zip of 2–7 MB.

## Prepared by CB

Reserved endings, `build.container.php` that may be `null`, `ContainerRequest` that can grow, PHP version in the image tag, one base for all versions, images and costs for every version, weekly CI for all of them.

## Risks

| Risk | Mitigation |
|---|---|
| Images pile up | Shared base; `apvm container status` lists each PHP's size; `container clean`. Consider removing PHP layers unused for 30 days |
| A PHP above the plugin's lowest gives a zip that fails on older sites | Say so in the summary when `platform_check.php` of the zip needs more than the header |

## Phases

| | What | Effort | Difficulty | Depends |
|---|---|---|---|---|
| P1 | Core: `ContainerRequest.php`, no warning CB T11 when the PHP was chosen, `stored_version` with the PHP, refusal below the header; tests with two versions side by side | S | medium | CB |
| P2 | CLI: `--php` in both commands, texts, JSON, README, skill | S | easy | P1 |
| P3 | Node.js: `php`, types, tests; ∥ P2 | S | easy | P1 |
| P4 | CI: one build with 8.4 beside 7.4; release | XS | easy | P2, P3 |
