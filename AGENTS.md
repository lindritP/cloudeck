# cloudeck: notes for coding agents

`CLAUDE.md` is a link to this file, so OpenCode and Claude Code read the same.

## What it is

Formerly awsdeck (renamed after v0.6); the local checkout may still be in a folder of that name.

A terminal UI for AWS in the style of k9s, in Rust with Ratatui. It works in any account without configuration: a list
of services, `:` jumps to a list, `enter` drills down, `d` shows details (`J` the raw JSON from the AWS CLI), `a`
opens the actions of a resource, `C` shows the view as AWS CLI commands. What sets it apart from claws, taws and
a9s: tag views across services, safety for production (protected profiles, typed names, read-only mode, action
log), speed and looks.

The plan, the decisions behind it and the phases are in [docs/PLAN.md](docs/PLAN.md); keep it up to date. The README
describes what works for users.

**Status:** v1.2 released; it added the AWS CLI commands of what cloudeck does (`C`, and in the confirmation and the
action log), VPC and the rest of EC2 (snapshots, AMIs, launch templates, key pairs) to EC2, S3, Lambda, CloudWatch
Logs with Live Tail, ECR, SSM, IAM, RDS, ECS, Route 53, AWS Backup, Cost Explorer (cached on disk: every request costs
1 cent), DynamoDB, SQS, SNS, EKS, load balancers, Secrets Manager and CloudFront, tags across services
(`:tag Key=value`, costs per tag with `$`) and comparing two resources (`space` marks, `=` compares). Released through
GitHub releases and a Homebrew tap in this repository (`Formula/`, written by the release workflow); not on crates.io.

## Working with the owner

- The owner writes in German: answer in German. Code, comments, commit messages, UI and docs are in English.
- Ask before decisions that change the plan; record them in docs/PLAN.md.
- Commits are made as `lindritP <lindrit@prekaj.at>` (set in this repo's git config, do not change it). Push to
  `main` on GitHub (`lindritP/cloudeck`, public) and check that CI passes (`gh run watch`).

## Safety with the owner's AWS account

- The profiles are in `~/.aws/config`. **All of them reach the production account** (an EC2 server with Docker
  Compose, S3 buckets with customer data). Use `readonly` for reading; the others are listed as protected in
  `~/.config/cloudeck/config.toml`.
- **Never run an action that changes something in the real account** (stop, delete, upload, invoke, put parameter,
  run document, …) without the owner's explicit consent. Test changes with `--demo` and unit tests.
- Commands on the production server through SSM only read (`docker ps`, `docker logs`).
- Live Tail is billed per minute: keep tests short. Cost Explorer costs 1 cent per request: open cost lists
  sparingly; answers are cached in `~/.cache/cloudeck/costs/` for 6 hours.
- **No real data in the public repo:** no account IDs, IPs, bucket, instance or profile names, e-mail addresses.
  Tests and the demo use `111122223333`, `203.0.113.x` and made-up names. Before committing, search the diff for the
  account ID (`aws sts get-caller-identity --profile readonly`), the server's public IP and the bucket names
  (`aws s3api list-buckets --profile readonly`); none may appear.

## Build and test

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -- --demo          # made-up data, no AWS account needed
```

- Screen tests are `insta` snapshots in `crates/cloudeck/src/ui/snapshots/`. After an intended UI change:
  `INSTA_UPDATE=always cargo test`, then read the changed `.snap` files before committing them.
- **Disk space is scarce on this Mac.** The AWS SDK crates are huge (`aws-sdk-ec2` alone ~900 MB per build).
  - Pass `-D warnings` to clippy as above, never through `RUSTFLAGS`: changing `RUSTFLAGS` rebuilds everything.
  - Dev-dependencies must not enable extra features on crates the build also uses (e.g. tokio's `test-util`):
    that builds the whole SDK a second time.
  - Build and test the whole workspace and pick tests by name (`cargo test --workspace cli::`), never one crate
    (`-p cloudeck-core`): alone, the core resolves fewer features of crates the SDK builds on (mio, time, …), which
    builds the whole SDK a second time as well.
  - Cargo keeps old builds after dependency changes; check `du -sh target` and run `cargo clean` when it grows
    past ~6 GB.
- CI (`.github/workflows/ci.yml`) runs lint and tests on Linux for pushes, macOS only weekly and for `v*` tags, and
  skips changes to Markdown only.

## Architecture

Two crates:

- `crates/cloudeck-core`: no terminal. Settings (`config.rs`), AWS profiles (`profiles.rs`), confirmation rules
  (`guard.rs`), action log (`audit.rs`), the resource model (`resource.rs`: `Kind`, `Scope`, `Item`, `Cell`,
  `Action`, `ActionSpec`), the catalogue of kinds (`catalog.rs`: titles, aliases, columns, actions, where an action
  leads), the AWS CLI command for every list, resource and action (`cli.rs`), one module per service in `services/`,
  and the `Backend` trait with `AwsBackend` and `DemoBackend`.
- `crates/cloudeck`: the TUI. `logo.rs` is the logo; after changing it, redraw the README's SVGs with
  `python3 scripts/logo-svg.py crates/cloudeck/src/logo.rs docs`. `app/` is a state machine: `App::update(Msg) -> Vec<Effect>` waits for nothing and draws
  nothing; `runtime.rs` carries out the effects (AWS calls as tokio tasks, programs that get the terminal, clipboard,
  action log). The screen is a stack of views (`app/views.rs`); answers carry the ID of the view that asked and are
  dropped if it is gone. `ui/` draws.

### Adding a kind of resource

1. `resource.rs`: a `Kind` variant, a `Scope` variant if it lives below another resource, `Action` variants.
2. `catalog.rs`: a `KindInfo` (service, title, aliases, columns, `top_level`, `refresh_secs`, `enter`, `paid`) and
   its actions in `actions()` (with `Risk` for anything that changes AWS); an action that opens another list says
   which in `list_of()`. A top-level kind also needs its place in the side bar (`GROUPS` in `app/views.rs`) and, to
   be reached from a tag, its ARN in `tags::locate`.
3. `cli.rs`: the AWS CLI commands in `list()`, `resource()` and `action()`; tests there ask for one for every list
   and every action that reaches AWS.
4. `services/<service>.rs`: list (one page, `Page.next` for the token), describe, act. Errors go through
   `errors::Errors::sdk`. Add the SDK crate to both `Cargo.toml` files.
5. `backend/aws.rs` and `backend/demo.rs`: dispatch, and made-up data for the demo; the test
   `every_list_of_the_catalogue_has_items_and_matching_columns` checks every top-level kind. Where the items and
   details are functions over the SDK's types (`services/vpc.rs`), the demo builds those types
   (`backend/demo/ec2.rs`) and shows them with the same code.
6. Tests: app behaviour in `app/tests.rs`, a snapshot in `ui/tests.rs`. `python3 scripts/check-cli.py` gives every
   command of the demo to the AWS CLI, which checks the arguments; nothing reaches AWS (made-up credentials, an
   endpoint nobody listens on).
7. Try it against the real account with the `readonly` profile, reading only.

### Rules the code relies on

- Everything that changes AWS has a `Risk`: it asks first (`guard::confirmation`), is blocked in read-only mode and
  is written to the action log.
- The commands of `cli.rs` are what `C`, the confirmation and the action log show, and what the raw JSON, the shells
  and the kubeconfig run. What cloudeck looks up before it acts is a `<…>` placeholder with a note; the value of a
  secret field (`Field::secret`) never appears in a command, a confirmation or the log.
- The key of an action must not be one a view takes first (`j`, `k`, `d`, `a`, `C`, …): the test
  `the_key_of_an_action_does_what_the_menu_does` presses every one.
- Live Tail sessions end whenever their view goes: views leave the stack only through `App::truncate_views`, which
  returns `Effect::StopTail` for them.
- SSM scripts (`host.rs`) must not contain double curly braces: SSM takes them for parameters.
- Lists marked `paid` (Cost Explorer) are never counted or reloaded on their own; `r` sends `fresh`, and the runtime
  calls `Backend::forget_cached` first.
- What is in a VPC (`catalog::VPC_LISTS`) is the list of the region with a filter: a kind offered there must take
  `Scope::Vpc` in its service (`vpc::in_vpc`), in the demo and in `cli::list` (`within`), or it shows the whole
  region.
- The columns of a list are dropped from the right when the terminal is too narrow (`ui/list.rs`): what matters
  most comes first, and the widths are those of real IDs, not of the demo's.
- The tokio workers have 8 MiB of stack (`main.rs`): unoptimised, a request through the SDK needs about 2 MiB, most
  of it for `AwsBackend::list`, where every arm of the match takes room of its own. The demo makes no SDK calls, so
  only a real account shows an overflow.
- Where an item's logs are and where a shell into it goes travel with the item (`Item::logs`, `Item::shell`).
- Times in cells are `Cell::time`; the UI shows them as ages relative to `App::now`, so snapshots use a fixed clock.

## Style

- Comments sparingly, for what the code cannot say (why, not what). Doc comments in plain sentences.
- Names and messages in plain English, as a user would say them.
- Follow the existing patterns; keep functions small; no new dependencies without a reason.
