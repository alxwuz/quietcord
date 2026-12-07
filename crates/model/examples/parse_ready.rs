//! Parse a READY dump (from `QUIETCORD_DUMP_READY=<file> quietcord console`) offline and print
//! what the client would see, so shape fixes can be checked without reconnecting to Discord.
//!
//!   cargo run -p model --example parse_ready -- ready.json

fn main() {
    let path = std::env::args().nth(1).expect("usage: parse_ready <ready.json>");
    let raw = std::fs::read_to_string(&path).expect("read dump");
    let mut r: model::guild::Ready = match serde_json::from_str(&raw) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("READY does not parse: {e}");
            std::process::exit(1);
        }
    };
    r.resolve_dm_recipients();
    let unnamed = r
        .private_channels
        .iter()
        .filter(|c| c.title().starts_with("channel "))
        .count();
    println!("guilds              {}", r.guilds.len());
    println!(
        "  channels          {}",
        r.guilds.iter().map(|g| g.channels.len()).sum::<usize>()
    );
    println!(
        "  roles             {}",
        r.guilds.iter().map(|g| g.roles.len()).sum::<usize>()
    );
    println!(
        "  unnamed guilds    {}",
        r.guilds.iter().filter(|g| g.name().is_empty()).count()
    );
    println!(
        "  with owner_id     {}",
        r.guilds.iter().filter(|g| g.owner_id().is_some()).count()
    );
    println!(
        "private channels    {} ({unnamed} without a name)",
        r.private_channels.len()
    );
    println!("read_state entries  {}", r.read_state.entries.len());
    println!(
        "  with mentions     {}",
        r.read_state
            .entries
            .iter()
            .filter(|e| e.mention_count > 0)
            .count()
    );
    println!("guild settings      {}", r.user_guild_settings.entries.len());
    println!(
        "  muted guilds      {}",
        r.user_guild_settings.entries.iter().filter(|s| s.muted).count()
    );
    println!(
        "merged_members      {} lists, {} with my roles",
        r.merged_members.len(),
        r.merged_members
            .iter()
            .filter(|m| m.iter().any(|m| m.user_id.map(|u| u.to_string()) == Some(r.user.id.clone())))
            .count()
    );
    println!(
        "friend presences    {} (+{} old-style)",
        r.merged_presences.friends.len(),
        r.presences.len()
    );
    println!(
        "sessions            {} (status \"{}\")",
        r.sessions.len(),
        r.sessions
            .iter()
            .find(|s| s.session_id == "all")
            .or(r.sessions.first())
            .map_or("", |s| s.status.as_str())
    );
}
