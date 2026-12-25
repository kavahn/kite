# Bridges: Discord, WhatsApp and friends

A bridge is a small program that runs next to your homeserver and mirrors another chat network
into Matrix. Once it's running, you log in to the other network by messaging the bridge's bot,
and from then on those chats are ordinary Matrix rooms: Kite, Element and every other
client see them.

Kite looks for the standard [mautrix](https://docs.mau.fi/bridges/) bots on your server.
**Settings → Connections** shows which ones exist; **Connect** opens an encrypted chat with the
bot and sends the login command, and the QR code (or next step) appears right there.

| Network | Bridge | Bot | Login |
|---|---|---|---|
| Discord | mautrix-discord | `@discordbot` | `login-qr`, scan with the Discord app |
| WhatsApp | mautrix-whatsapp | `@whatsappbot` | `login qr`, scan in Linked devices |
| Signal | mautrix-signal | `@signalbot` | `login`, scan in Linked devices |
| Telegram | mautrix-telegram | `@telegrambot` | `login`, phone number + code |
| Slack | mautrix-slack | `@slackbot` | `login` |
| Instagram / Messenger | mautrix-meta | `@metabot` | `login` |
| Google Messages (SMS/RCS) | mautrix-gmessages | `@gmessagesbot` | `login qr` |
| Bluesky | mautrix-bluesky | `@blueskybot` | `login` |

## What carries over

Messages, replies, edits, deletions, reactions, images, files, typing and read receipts.
Discord servers become spaces and channels become rooms. **Voice and video calls don't**:
no bridge carries Discord calls, so calls stay inside Matrix.

Logging in with your own Discord account isn't something Discord officially allows (it counts
as a "self-bot"). Bans for normal use are rare, but possible.

## Setting one up (server side)

Each bridge is one container. The mautrix docs cover it in detail
([Docker setup](https://docs.mau.fi/bridges/general/docker-setup.html),
[registering appservices](https://docs.mau.fi/bridges/general/registering-appservices.html));
the short version:

1. Back up your Synapse config and database.
2. Add the bridge container to the same compose project as Synapse so it can reach
   `http://synapse:8008` without opening ports. Give it a database (Postgres, or SQLite for a
   single user).
3. Start it once to generate `config.yaml`, then set:
   - `homeserver.address` and `homeserver.domain`
   - `bridge.permissions`: your server as `user`, your account as `admin`, nobody else
   - `bridge.encryption.allow: true` and `default: true`. The login QR code is as good as a
     password, and Kite always talks to bridge bots in encrypted chats.
   - backfill on, if you want recent history
4. Generate `registration.yaml`, list it under `app_service_config_files` in
   `homeserver.yaml` and restart Synapse.
5. Optional, recommended: [double puppeting](https://docs.mau.fi/bridges/general/double-puppeting.html),
   so messages you send from the Discord app show up as you rather than a ghost user.
6. Start the bridge, open Kite → Settings → Connections → Connect.

To turn a bridge off, remove its line from `app_service_config_files` and restart Synapse.
