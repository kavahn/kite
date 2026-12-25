//! Bridges (mautrix) that bring other chat networks into Matrix. The server runs them; the app
//! finds their bots, opens a private chat with one and sends it commands such as `login`.

use crate::icons::Icon;

pub struct Bridge {
    pub name: &'static str,
    /// Bot localpart; the full ID is `@bot:your.server`.
    pub bot: &'static str,
    pub icon: Icon,
    /// Command that starts logging in.
    pub login: &'static str,
    pub how: &'static str,
}

pub const BRIDGES: &[Bridge] = &[
    Bridge {
        name: "Discord",
        bot: "discordbot",
        icon: Icon::Discord,
        login: "login-qr",
        how: "Scan the QR code with the Discord app (Settings → Scan QR Code). Servers become spaces, channels become rooms, DMs come too.",
    },
    Bridge {
        name: "WhatsApp",
        bot: "whatsappbot",
        icon: Icon::WhatsApp,
        login: "login qr",
        how: "Scan the QR code in WhatsApp → Linked devices.",
    },
    Bridge {
        name: "Signal",
        bot: "signalbot",
        icon: Icon::Signal,
        login: "login",
        how: "Scan the QR code in Signal → Settings → Linked devices.",
    },
    Bridge {
        name: "Telegram",
        bot: "telegrambot",
        icon: Icon::Telegram,
        login: "login",
        how: "The bot asks for your phone number and the code Telegram sends you.",
    },
    Bridge {
        name: "Slack",
        bot: "slackbot",
        icon: Icon::Slack,
        login: "login",
        how: "The bot walks you through signing in to a workspace.",
    },
    Bridge {
        name: "Instagram & Messenger",
        bot: "metabot",
        icon: Icon::Instagram,
        login: "login",
        how: "The bot asks you to sign in to Instagram or Facebook and paste the cookies it needs.",
    },
    Bridge {
        name: "Google Messages",
        bot: "gmessagesbot",
        icon: Icon::Sms,
        login: "login qr",
        how: "Scan the QR code in Google Messages → Device pairing. Brings your phone's SMS/RCS.",
    },
    Bridge {
        name: "Bluesky",
        bot: "blueskybot",
        icon: Icon::Bluesky,
        login: "login",
        how: "Log in with your handle and an app password.",
    },
];

/// Icon for a room's bridged network, from the name the bridge puts in the room state.
pub fn icon_for(network: &str) -> Icon {
    let n = network.to_ascii_lowercase();
    if n.contains("discord") {
        Icon::Discord
    } else if n.contains("whatsapp") {
        Icon::WhatsApp
    } else if n.contains("signal") {
        Icon::Signal
    } else if n.contains("telegram") {
        Icon::Telegram
    } else if n.contains("slack") {
        Icon::Slack
    } else if n.contains("instagram") {
        Icon::Instagram
    } else if n.contains("messenger") || n.contains("facebook") || n.contains("meta") {
        Icon::Messenger
    } else if n.contains("bluesky") {
        Icon::Bluesky
    } else if n.contains("sms") || n.contains("gmessages") || n.contains("google") {
        Icon::Sms
    } else {
        Icon::Link
    }
}

/// What the backend found for one bridge.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub bot: String,
    /// The bot exists on this server.
    pub available: bool,
    /// Our private chat with the bot, if there is one.
    pub chat: Option<matrix_sdk::ruma::OwnedRoomId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_icons() {
        assert_eq!(icon_for("Discord"), Icon::Discord);
        assert_eq!(icon_for("whatsapp"), Icon::WhatsApp);
        assert_eq!(icon_for("Facebook Messenger"), Icon::Messenger);
        assert_eq!(icon_for("IRC"), Icon::Link);
        let mut bots: Vec<_> = BRIDGES.iter().map(|b| b.bot).collect();
        bots.dedup();
        assert_eq!(bots.len(), BRIDGES.len());
    }
}
