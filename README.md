# University of Utah CS Discord Bot

This is a bot for the University of Utah CS Discord, written in Rust.

## Contributions

Feel free to open a PR with any changes, either taking something from issues or doing something yourself!

You can also open an issue if you have a suggestion or bug report.

## First time setup

You'll need a recent stable Rust. You can install it from https://rustup.rs/.
You'll also need a C compiler, and on Linux `pkg-config` and the OpenSSL headers (`pkg-config libssl-dev` on Debian and Ubuntu).

If you haven't learned rust, you'll need to. [Learn from the book](https://doc.rust-lang.org/book/).

### Get the code

Clone this repo (or your fork) and `cd` into it.

```bash
git clone https://github.com/coravacav/uofu-cs-discord-bot.git
cd uofu-cs-discord-bot
```

### Create the Discord bot

1. Go to https://discord.com/developers/applications and click "New Application".
2. On the "Bot" page, under "Privileged Gateway Intents", enable **Server Members Intent** and **Message Content Intent**.
   Discord refuses the connection without them. Presence Intent isn't needed.
3. Still on the "Bot" page, click "Reset Token" and put the token in `.env` at the root of the project. Never commit it.

   ```env
   DISCORD_TOKEN="your token"
   ```

   `/trackflight` and `/planeinfo` also need an `AIRLABS_API_KEY` from https://airlabs.co/. Everything else works without it.
4. Under "OAuth2", generate a URL with the `bot` and `applications.commands` scopes and open it to invite the bot to your
   test server. For everything to work it needs these permissions: View Channels, Send Messages, Embed Links, Attach Files,
   Read Message History, Add Reactions, Manage Messages, Manage Channels, Manage Roles, Manage Nicknames and
   Moderate Members (timeouts).
5. In the server's role settings, drag the bot's role above the roles it should hand out and the members it should time out.

### Point the config at your server

There is no server ID to set, the bot responds in every server it's invited to. But `config.toml` is full of role, channel and
user IDs from the University of Utah CS Discord, which you'll have to replace with your own.

To copy IDs, turn on Developer Mode in Discord's settings (under "Advanced"), then right click a role, channel or user
and pick "Copy ID".

| Setting | What it is |
| --- | --- |
| `bot_react_role_id` | Role that opts in to automatic replies and yeets, given by `/reactme` |
| `dog_react_role_id` | Role given by `/woof` |
| `mod_role_id` | Moderator role that can see newly created class categories |
| `owner_user_id` | You. Anyone else who tries an owner-only command is **timed out** |
| `error_notification_user_id` | Who gets a DM when the bot logs an error. Remove it to turn this off |
| `sathya_user_id` | The only user who can use `/sathya` |
| `anon_notify_channel_id` | Channel for `/anon_notify` messages and backup notices |
| `wordle_channel_id` | The only channel for the Wordle bot, its messages **are deleted** everywhere else |
| `politics_channel_id` | Channel where automatic replies never ping the owner |
| `course_request_channel_id` | Channel suggested when a class doesn't exist |
| `protected_class_categories` | Categories the class channel backup and reset commands leave alone |
| `channel_id` and `ignored_channel_ids` under `[[starboards]]` | Where popular messages are posted, and channels that don't count |

Use `[]` for lists you don't need. Except for `error_notification_user_id`, don't just remove a setting: for the
top-level ones the bot either won't start or falls back to the University of Utah ID. `wordle_bot_id` is the Wordle bot itself, so keep it.
Some `[[responses]]` also mention specific users and emojis by ID; they're harmless, but you may want to remove them.

Please don't include your test server's IDs in a PR.

### Run it

```bash
cargo run -- --dry-run # check the token is set, the config and the database, without starting the bot
cargo run
```

The bot reloads `config.toml` when you save it, and creates its database at `db/kingfisher.sqlite`.
If the slash commands don't show up, restart Discord.

Debug builds don't download the course catalog, so commands that look up courses (like `/catalog`) won't find any.
Use `cargo run --release` for those.

### Before opening a PR

CI runs these, so save yourself the wait:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
```

New commands go in `bot-lib/src/commands/`, the command list in `bot/src/main.rs`, and `help_text` in `config.toml`.
The first `///` paragraph on a slash command is its description in Discord, which allows at most 100 characters.

## Running in Docker (production)

The bot runs as the `kingfisher` compose project (container `kingfisher-bot`). The repo checkout is
bind-mounted at `/app` as the bot's working directory, so `.env`, `config.toml` (hot-reloaded),
`db/kingfisher.sqlite`, `debug.json` and `extracts/` stay in the repo dir and are never baked into the image.
The container restarts automatically (`restart: unless-stopped`), including after Docker Desktop starts at login.

```sh
just deploy     # rebuild the image and restart the bot (the update path after `git pull`)
just build      # build only (cargo deps cached, rebuilds are incremental)
just up         # start without rebuilding
just down       # stop and remove the container
just restart    # restart the container
just logs       # follow logs
just status     # container state + restart count
just shell      # shell inside the container
just health     # healthcheck state and recent results
just sql "..."  # query the live database (no argument: interactive sqlite3 shell)
just db-check   # SQLite integrity and foreign key check
just backup-db  # online SQLite backup to backups/kingfisher-<timestamp>.sqlite (no downtime)
```

Never run `cargo run`/`target/release/bot` against `db/kingfisher.sqlite` while the container is up:
SQLite's file locks do not protect across the Docker VM boundary; use `just sql` to query the live database. The stack shows up in Portainer as an external stack
(`kingfisher`); since the image is built locally, update it with `just deploy`, not Portainer's redeploy.
