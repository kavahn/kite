# Bridge plan: Discord and other networks in matrix-client

Status: **plan only. Nothing on the server has been changed.** Every step marked
**[server]** needs your explicit go-ahead first. Steps marked **[client]** only
touch this repo.

## How it works

A bridge is a separate program running next to Synapse. Synapse gives it a
namespace of virtual users (`@discord_123:talk.kavahn.com`) through an
*appservice registration*. You log in to the remote network once (by DMing the
bridge bot), and from then on every Discord/WhatsApp/... chat shows up as a
normal Matrix room, so matrix-client, Element and anything else see it for free.

With **double puppeting**, messages you send from the Discord app itself also
show up as *you* in Matrix (not as a ghost user), and read receipts sync both ways.
With **end-to-bridge encryption** the bridged rooms are E2EE between your
devices and the bridge.

## Which bridges (Dec 2026)

| Network | Bridge | Notes |
|---|---|---|
| Discord | `mautrix-discord` v0.7.x | Still the legacy codebase; the bridgev2 rewrite was not released as of the last news (Aug 2026). Bridges DMs, group DMs and servers (each guild becomes a space). **No voice/video/screen share**: Discord calls do not come through any bridge. |
| WhatsApp | `mautrix-whatsapp` | bridgev2, mature. Login by QR from the phone. |
| Signal | `mautrix-signal` | bridgev2. Linked-device login by QR. |
| Telegram | `mautrix-telegram` | Go/bridgev2 since April 2026. |
| Instagram / Messenger | `mautrix-meta` | bridgev2. Meta accounts occasionally get checkpointed. |
| Slack, Google Messages, Bluesky | `mautrix-slack`, `-gmessages`, `-bluesky` | Optional. |

**Discord risk:** logging in with your user account (token or QR) makes the bridge a
"self-bot" under Discord's terms. Bans are rare for normal use but possible.
The safer alternative is relay mode with a Discord bot account, but then you
only see the servers you can add the bot to, and no DMs.

**Decision (2026-12-25): use your own Discord account** (`login-qr`), for DMs
and every server, accepting the small ban risk.

## Phase 1: server setup [server]

Done one bridge at a time, Discord first. Everything is reversible: removing the
registration line and restarting Synapse turns a bridge off.

1. **Backup:** copy `homeserver.yaml` and a Synapse DB dump.
2. **Database:** one Postgres database per bridge (`mautrix_discord`, ...), in the
   existing Postgres if Synapse already uses one, otherwise a small Postgres
   container. SQLite also works for one user.
3. **Container:** add `dock.mau.dev/mautrix/discord` to the same compose project
   / TrueNAS custom app as Synapse, so it can reach `http://synapse:8008` without
   exposing new ports. Data volume `./mautrix-discord:/data`.
4. **Config** (`config.yaml`, generated on first start):
   - `homeserver.address: http://synapse:8008`, `domain: talk.kavahn.com`
   - `appservice.address: http://mautrix-discord:29334`
   - `bridge.permissions`: `"talk.kavahn.com": user`, `"@kavahn:talk.kavahn.com": admin`
     (no one else on other servers can use it)
   - `bridge.encryption.allow: true`, `default: true` (end-to-bridge encryption)
   - `bridge.backfill` on for DMs (pulls recent history)
5. **Registration:** generate `registration.yaml`, add it under
   `app_service_config_files` in `homeserver.yaml`, restart Synapse.
6. **Double puppeting (appservice method):** one extra small registration
   (`doublepuppet.yaml`, `sender_localpart` random, `url: null`, user namespace
   `@.*:talk.kavahn.com`), referenced as `as_token:...` under
   `double_puppet.secrets` in each bridge config. One-time; every later bridge reuses it.
7. **Start the bridge**, then DM `@discordbot:talk.kavahn.com`, send `login-qr`,
   scan it with the Discord phone app. Guilds you want: `guilds bridge <id>`.
8. Repeat 2–7 for each extra network (WhatsApp `login qr`, Signal `login`, ...).

The Synapse version (1.167.1), LiveKit, lk-jwt-service and Element Call are not
touched. Calls keep working exactly as now.

## Phase 2: client work so bridged chats feel native [client]

Today matrix-client only renders plain text. Discord traffic is mostly
images, replies, reactions, edits and custom emoji, so this phase matters more
than the server side. In order:

1. **Media:** inline images/GIFs/stickers and video thumbnails, file download,
   encrypted attachments, authenticated media (`/_matrix/client/v1/media`).
   Also needed for bridge login QR codes.
2. **Rich text:** HTML `formatted_body` (bold, code blocks, spoilers, links,
   mentions), custom emoji as inline `mxc://` images.
3. **Replies, edits (`m.replace`), deletions, reactions** (display + send).
4. **Threads:** Discord threads arrive as Matrix threads; show them in a side panel.
5. **Connections page** in Settings: list bridges found via `m.bridge` state,
   one-click "Connect Discord" that opens the bot DM and starts `login-qr`,
   showing the QR inline; status (connected / logged out) from bot replies.
6. **Per-network niceties:** network icon on rooms and spaces (already labelled),
   per-network notification mute, typing indicators, read receipts.

Discord voice channels will appear as rooms with no call. Calls only work
inside Matrix (matrix-client ↔ Element Call).

## Open questions for you

- Which networks besides Discord?
- Is Synapse deployed as a TrueNAS custom app / compose file, and does it use Postgres?
- OK to start Phase 2 (client only) now, before any server work?
