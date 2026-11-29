#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod analysis;
mod api;
mod sounds;
mod tunnel;

use chess::{Board, Color, File, Piece, Rank, Square};
use chessrena::game::{first_seat_gets_white, Game, Outcome, PlayedMove};
use eframe::egui;
use rand::{rngs::OsRng, RngCore};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    str::FromStr,
    sync::Arc,
    time::Duration,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub(crate) struct MatchRecord {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) white_name: String,
    pub(crate) black_name: String,
    pub(crate) status: String,
    pub(crate) fen: String,
    pub(crate) moves: String,
    pub(crate) is_open: bool,
    pub(crate) result: Option<String>,
    pub(crate) winner_color: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ChatMessage {
    pub(crate) id: i64,
    pub(crate) sender_seat: u8,
    pub(crate) sender_name: String,
    pub(crate) text: String,
    pub(crate) created_at: i64,
    pub(crate) acknowledged_at: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentSeat {
    pub(crate) seat: u8,
    pub(crate) name: Option<String>,
    pub(crate) registered: bool,
    pub(crate) ready: bool,
    pub(crate) color: Option<String>,
}

pub(crate) struct CreatedMatch {
    pub(crate) id: i64,
    pub(crate) first_invite: String,
    pub(crate) second_invite: String,
}

const MAX_CHAT_CHARS: usize = 500;
const MAX_CHAT_MESSAGES: i64 = 1000;
const PIECE_PNGS: [&[u8]; 12] = [
    include_bytes!("../assets/chesspieces/kaneo/wK.png"),
    include_bytes!("../assets/chesspieces/kaneo/wQ.png"),
    include_bytes!("../assets/chesspieces/kaneo/wR.png"),
    include_bytes!("../assets/chesspieces/kaneo/wB.png"),
    include_bytes!("../assets/chesspieces/kaneo/wN.png"),
    include_bytes!("../assets/chesspieces/kaneo/wP.png"),
    include_bytes!("../assets/chesspieces/kaneo/bK.png"),
    include_bytes!("../assets/chesspieces/kaneo/bQ.png"),
    include_bytes!("../assets/chesspieces/kaneo/bR.png"),
    include_bytes!("../assets/chesspieces/kaneo/bB.png"),
    include_bytes!("../assets/chesspieces/kaneo/bN.png"),
    include_bytes!("../assets/chesspieces/kaneo/bP.png"),
];

pub(crate) struct Store {
    db: Connection,
}

impl Store {
    pub(crate) fn open(path: PathBuf) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        Self::from_connection(db)
    }

    fn from_connection(db: Connection) -> rusqlite::Result<Self> {
        db.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS matches (
                 id INTEGER PRIMARY KEY,
                 name TEXT NOT NULL COLLATE NOCASE UNIQUE,
                 white_name TEXT NOT NULL DEFAULT 'Waiting for agent',
                 black_name TEXT NOT NULL DEFAULT 'Waiting for agent',
                 status TEXT NOT NULL DEFAULT 'Waiting',
                 fen TEXT NOT NULL,
                 moves TEXT NOT NULL DEFAULT '',
                 updated_at INTEGER NOT NULL,
                 is_open INTEGER NOT NULL DEFAULT 0,
                 result TEXT,
                 winner_color TEXT
             );
             CREATE TABLE IF NOT EXISTS agent_seats (
                 match_id INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
                 seat INTEGER NOT NULL CHECK(seat IN (1, 2)),
                 token_hash TEXT NOT NULL,
                 agent_name TEXT,
                 registered INTEGER NOT NULL DEFAULT 0,
                 ready INTEGER NOT NULL DEFAULT 0,
                 color TEXT,
                 PRIMARY KEY(match_id, seat),
                 UNIQUE(match_id, token_hash)
             );
             CREATE TABLE IF NOT EXISTS chat_messages (
                 id INTEGER PRIMARY KEY,
                 match_id INTEGER NOT NULL REFERENCES matches(id) ON DELETE CASCADE,
                 sender_seat INTEGER NOT NULL CHECK(sender_seat IN (1, 2)),
                 sender_name TEXT NOT NULL,
                 text TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 acknowledged_at INTEGER
             );
             CREATE UNIQUE INDEX IF NOT EXISTS one_pending_chat_per_match
                 ON chat_messages(match_id) WHERE acknowledged_at IS NULL;",
        )?;
        for (column, definition) in [
            ("is_open", "INTEGER NOT NULL DEFAULT 0"),
            ("result", "TEXT"),
            ("winner_color", "TEXT"),
        ] {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('matches') WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                db.execute_batch(&format!(
                    "ALTER TABLE matches ADD COLUMN {column} {definition}"
                ))?;
            }
        }
        Ok(Self { db })
    }

    pub(crate) fn list(&self) -> rusqlite::Result<Vec<MatchRecord>> {
        let mut stmt = self.db.prepare(
            "SELECT id, name, white_name, black_name, status, fen, moves, is_open, result, winner_color
             FROM matches ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(MatchRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                white_name: row.get(2)?,
                black_name: row.get(3)?,
                status: row.get(4)?,
                fen: row.get(5)?,
                moves: row.get(6)?,
                is_open: row.get::<_, i64>(7)? != 0,
                result: row.get(8)?,
                winner_color: row.get(9)?,
            })
        })?;
        rows.collect()
    }

    pub(crate) fn get(&self, id: i64) -> rusqlite::Result<Option<MatchRecord>> {
        self.db.query_row(
            "SELECT id, name, white_name, black_name, status, fen, moves, is_open, result, winner_color FROM matches WHERE id = ?1",
            [id],
            |row| Ok(MatchRecord {
                id: row.get(0)?, name: row.get(1)?, white_name: row.get(2)?, black_name: row.get(3)?,
                status: row.get(4)?, fen: row.get(5)?, moves: row.get(6)?,
                is_open: row.get::<_, i64>(7)? != 0, result: row.get(8)?, winner_color: row.get(9)?,
            }),
        ).optional()
    }

    pub(crate) fn seat_for_token(&self, match_id: i64, token: &str) -> Result<AgentSeat, String> {
        let hashed = hash_token(token);
        self.db.query_row(
            "SELECT seat, agent_name, registered, ready, color FROM agent_seats WHERE match_id = ?1 AND token_hash = ?2",
            params![match_id, hashed],
            |row| Ok(AgentSeat {
                seat: row.get(0)?, name: row.get(1)?, registered: row.get::<_, i64>(2)? != 0,
                ready: row.get::<_, i64>(3)? != 0, color: row.get(4)?,
            }),
        ).map_err(|_| "Invalid match invitation".to_owned())
    }

    pub(crate) fn register_agent(
        &self,
        match_id: i64,
        token: &str,
        name: &str,
    ) -> Result<AgentSeat, String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
            return Err("Agent name must be 1 to 40 visible characters".to_owned());
        }
        let seat = self.seat_for_token(match_id, token)?;
        let current = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if !current.is_open || current.status == "In progress" {
            return Err(
                "Agents can register only while the match is open and waiting, paused, or finished"
                    .to_owned(),
            );
        }
        let other_names: Vec<String> = {
            let mut stmt = self.db.prepare("SELECT agent_name FROM agent_seats WHERE match_id = ?1 AND seat != ?2 AND agent_name IS NOT NULL").map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![match_id, seat.seat], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        if other_names
            .iter()
            .any(|other| other.trim().to_lowercase() == name.to_lowercase())
        {
            return Err("That agent name is already used in this match".to_owned());
        }
        self.db.execute("UPDATE agent_seats SET agent_name = ?1, registered = 1, ready = 0 WHERE match_id = ?2 AND seat = ?3", params![name, match_id, seat.seat]).map_err(|e| e.to_string())?;
        self.seat_for_token(match_id, token)
    }

    pub(crate) fn mark_agent_ready(&self, match_id: i64, token: &str) -> Result<AgentSeat, String> {
        let seat = self.seat_for_token(match_id, token)?;
        if !seat.registered {
            return Err("Register an agent name before marking ready".to_owned());
        }
        let current = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if !current.is_open || !["Waiting", "Paused", "Finished"].contains(&current.status.as_str())
        {
            return Err("This match is closed or cannot accept ready agents".to_owned());
        }
        self.db
            .execute(
                "UPDATE agent_seats SET ready = 1 WHERE match_id = ?1 AND seat = ?2",
                params![match_id, seat.seat],
            )
            .map_err(|e| e.to_string())?;
        self.seat_for_token(match_id, token)
    }

    pub(crate) fn seats(&self, match_id: i64) -> rusqlite::Result<Vec<AgentSeat>> {
        let mut stmt = self.db.prepare("SELECT seat, agent_name, registered, ready, color FROM agent_seats WHERE match_id = ?1 ORDER BY seat")?;
        let rows = stmt.query_map([match_id], |row| {
            Ok(AgentSeat {
                seat: row.get(0)?,
                name: row.get(1)?,
                registered: row.get::<_, i64>(2)? != 0,
                ready: row.get::<_, i64>(3)? != 0,
                color: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    fn chat_access(&self, match_id: i64, seat: &AgentSeat) -> Result<(), String> {
        let (is_open, status, ready_count, registered, ready, has_name): (
            i64,
            String,
            i64,
            i64,
            i64,
            i64,
        ) = self
            .db
            .query_row(
                "SELECT m.is_open, m.status,
                    (SELECT COUNT(*) FROM agent_seats WHERE match_id = m.id AND registered = 1 AND ready = 1),
                    COALESCE((SELECT registered FROM agent_seats WHERE match_id = m.id AND seat = ?2), 0),
                    COALESCE((SELECT ready FROM agent_seats WHERE match_id = m.id AND seat = ?2), 0),
                    COALESCE((SELECT agent_name IS NOT NULL FROM agent_seats WHERE match_id = m.id AND seat = ?2), 0)
                 FROM matches m WHERE m.id = ?1",
                params![match_id, seat.seat],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .map_err(|_| "Match not found".to_owned())?;
        if is_open == 0 {
            return Err("This match is closed".to_owned());
        }
        if !["Waiting", "In progress", "Paused", "Finished"].contains(&status.as_str()) {
            return Err("Chat is unavailable for this match".to_owned());
        }
        if ready_count != 2 || registered == 0 || ready == 0 || has_name == 0 {
            return Err(
                "Both agents must be registered and ready before chat is available".to_owned(),
            );
        }
        Ok(())
    }

    pub(crate) fn chat_enabled(&self, match_id: i64) -> Result<bool, String> {
        let record = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if !record.is_open
            || !["Waiting", "In progress", "Paused", "Finished"].contains(&record.status.as_str())
        {
            return Ok(false);
        }
        let seats = self.seats(match_id).map_err(|e| e.to_string())?;
        Ok(seats.len() == 2 && seats.iter().all(|seat| seat.registered && seat.ready))
    }

    pub(crate) fn chat_messages(&self, match_id: i64) -> rusqlite::Result<Vec<ChatMessage>> {
        let mut stmt = self.db.prepare(
            "SELECT id, sender_seat, sender_name, text, created_at, acknowledged_at
             FROM chat_messages WHERE match_id = ?1 ORDER BY id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![match_id, MAX_CHAT_MESSAGES], |row| {
            Ok(ChatMessage {
                id: row.get(0)?,
                sender_seat: row.get(1)?,
                sender_name: row.get(2)?,
                text: row.get(3)?,
                created_at: row.get(4)?,
                acknowledged_at: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub(crate) fn has_pending_chat_for_seat(
        &self,
        match_id: i64,
        seat: u8,
    ) -> Result<bool, String> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE match_id = ?1 AND sender_seat != ?2 AND acknowledged_at IS NULL)",
            params![match_id, seat],
            |row| row.get(0),
        ).map_err(|e| e.to_string())
    }

    pub(crate) fn send_chat(&self, match_id: i64, token: &str, text: &str) -> Result<i64, String> {
        let text = validate_chat_text(text)?.ok_or("Message cannot be empty")?;
        let seat = self.seat_for_token(match_id, token)?;
        self.chat_access(match_id, &seat)?;
        let transaction = self.db.unchecked_transaction().map_err(|e| e.to_string())?;
        let open_row = transaction
            .execute(
                "UPDATE matches SET is_open = is_open WHERE id = ?1 AND is_open = 1",
                [match_id],
            )
            .map_err(|e| e.to_string())?;
        if open_row != 1 {
            return Err("This match is closed".to_owned());
        }
        self.chat_access(match_id, &seat)?;
        let pending: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE match_id = ?1 AND acknowledged_at IS NULL)",
            [match_id],
            |row| row.get(0),
        ).map_err(|e| e.to_string())?;
        if pending {
            return Err("A message is already awaiting acknowledgment".to_owned());
        }
        let count: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM chat_messages WHERE match_id = ?1",
                [match_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if count >= MAX_CHAT_MESSAGES {
            return Err("This match has reached its chat history limit".to_owned());
        }
        let name = seat.name.as_deref().ok_or("Register before chatting")?;
        transaction
            .execute(
                "INSERT INTO chat_messages(match_id, sender_seat, sender_name, text, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5)",
                params![match_id, seat.seat, name, text, now()],
            )
            .map_err(|e| e.to_string())?;
        let id = transaction.last_insert_rowid();
        transaction
            .execute(
                "UPDATE matches SET updated_at = ?1 WHERE id = ?2",
                params![now(), match_id],
            )
            .map_err(|e| e.to_string())?;
        transaction.commit().map_err(|e| e.to_string())?;
        Ok(id)
    }

    pub(crate) fn acknowledge_chat(
        &self,
        match_id: i64,
        token: &str,
        message_id: i64,
        reply: Option<&str>,
    ) -> Result<(), String> {
        let reply = reply.map(validate_chat_text).transpose()?.flatten();
        let seat = self.seat_for_token(match_id, token)?;
        self.chat_access(match_id, &seat)?;
        let transaction = self.db.unchecked_transaction().map_err(|e| e.to_string())?;
        let open_row = transaction
            .execute(
                "UPDATE matches SET is_open = is_open WHERE id = ?1 AND is_open = 1",
                [match_id],
            )
            .map_err(|e| e.to_string())?;
        if open_row != 1 {
            return Err("This match is closed".to_owned());
        }
        self.chat_access(match_id, &seat)?;
        let pending = transaction
            .query_row(
                "SELECT id, sender_seat FROM chat_messages
             WHERE match_id = ?1 AND acknowledged_at IS NULL",
                [match_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, u8>(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let (pending_id, sender_seat) =
            pending.ok_or("There is no message awaiting acknowledgment")?;
        if pending_id != message_id || sender_seat == seat.seat {
            return Err("That message is not awaiting acknowledgment from this agent".to_owned());
        }
        if reply.is_some() {
            let count: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM chat_messages WHERE match_id = ?1",
                    [match_id],
                    |row| row.get(0),
                )
                .map_err(|e| e.to_string())?;
            if count >= MAX_CHAT_MESSAGES {
                return Err("This match has reached its chat history limit".to_owned());
            }
        }
        transaction.execute(
            "UPDATE chat_messages SET acknowledged_at = ?1 WHERE id = ?2 AND acknowledged_at IS NULL",
            params![now(), pending_id],
        ).map_err(|e| e.to_string())?;
        if let Some(reply) = reply {
            let name = seat.name.as_deref().ok_or("Register before replying")?;
            transaction.execute(
                "INSERT INTO chat_messages(match_id, sender_seat, sender_name, text, created_at)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![match_id, seat.seat, name, reply, now()],
            ).map_err(|e| e.to_string())?;
        }
        transaction
            .execute(
                "UPDATE matches SET updated_at = ?1 WHERE id = ?2",
                params![now(), match_id],
            )
            .map_err(|e| e.to_string())?;
        transaction.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn resign(&self, match_id: i64, token: &str) -> Result<(), String> {
        let seat = self.seat_for_token(match_id, token)?;
        self.chat_access(match_id, &seat)?;
        let record = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if !["In progress", "Paused"].contains(&record.status.as_str()) || seat.color.is_none() {
            return Err("An agent can resign only after a match has started".to_owned());
        }
        let resigned_color = seat.color.as_deref().ok_or("Agent color is not assigned")?;
        let winner_color = if resigned_color == "white" {
            "black"
        } else {
            "white"
        };
        let changed = self.db.execute(
            "UPDATE matches SET status = 'Finished', result = 'resignation', winner_color = ?1, updated_at = ?2
             WHERE id = ?3 AND is_open = 1 AND status IN ('In progress', 'Paused')",
            params![winner_color, now(), match_id],
        ).map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("This match can no longer be resigned".to_owned());
        }
        Ok(())
    }

    pub(crate) fn start_match(&self, match_id: i64) -> Result<(), String> {
        let record = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if !record.is_open || (record.status != "Waiting" && record.status != "Paused") {
            return Err("This match cannot be started from its current state".to_owned());
        }
        let seats = self.seats(match_id).map_err(|e| e.to_string())?;
        if seats.len() != 2 || seats.iter().any(|s| !s.registered || !s.ready) {
            return Err("Both agents must register and mark ready first".to_owned());
        }
        let active: i64 = self
            .db
            .query_row(
                "SELECT COUNT(*) FROM matches WHERE status = 'In progress' AND id != ?1",
                [match_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if active > 0 {
            return Err("Only one match can run at a time".to_owned());
        }
        if seats.iter().any(|seat| seat.color.is_none()) {
            let first_is_white = first_seat_gets_white().map_err(|e| e.to_string())?;
            let (first_color, second_color) = if first_is_white {
                ("white", "black")
            } else {
                ("black", "white")
            };
            self.db.execute("UPDATE agent_seats SET color = CASE seat WHEN 1 THEN ?1 ELSE ?2 END WHERE match_id = ?3", params![first_color, second_color, match_id]).map_err(|e| e.to_string())?;
        }
        let changed = self.db.execute("UPDATE matches SET status = 'In progress', result = NULL, winner_color = NULL, white_name = (SELECT agent_name FROM agent_seats WHERE match_id = ?1 AND color = 'white'), black_name = (SELECT agent_name FROM agent_seats WHERE match_id = ?1 AND color = 'black'), updated_at = ?2 WHERE id = ?1 AND is_open = 1 AND status IN ('Waiting', 'Paused')", params![match_id, now()]).map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("This match was closed before it could start".to_owned());
        }
        Ok(())
    }

    #[cfg(test)]
    fn create(&self) -> rusqlite::Result<i64> {
        self.create_with_invites().map(|created| created.id)
    }

    pub(crate) fn create_with_invites(&self) -> rusqlite::Result<CreatedMatch> {
        let mut n = 1;
        loop {
            let name = format!("New match {n}");
            let exists: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM matches WHERE name = ?1 COLLATE NOCASE)",
                [&name],
                |r| r.get(0),
            )?;
            if !exists {
                self.db.execute(
                    "INSERT INTO matches(name, status, fen, updated_at, is_open) VALUES(?1, 'Waiting', ?2, ?3, 1)",
                    params![name, Board::default().to_string(), now()],
                )?;
                let id = self.db.last_insert_rowid();
                let (first_invite, second_invite) = self.mint_invites(id)?;
                return Ok(CreatedMatch {
                    id,
                    first_invite,
                    second_invite,
                });
            }
            n += 1;
        }
    }

    fn mint_invites(&self, match_id: i64) -> rusqlite::Result<(String, String)> {
        let first = random_invite_token()?;
        let second = random_invite_token()?;
        for (seat, token) in [(1_i64, &first), (2_i64, &second)] {
            self.db.execute(
                "INSERT INTO agent_seats(match_id, seat, token_hash) VALUES(?1, ?2, ?3)
                 ON CONFLICT(match_id, seat) DO UPDATE SET token_hash = excluded.token_hash, registered = 0, ready = 0",
                params![match_id, seat, hash_token(token)],
            )?;
        }
        Ok((first, second))
    }

    pub(crate) fn rotate_invites(&self, match_id: i64) -> Result<(String, String), String> {
        let record = self
            .get(match_id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if record.status == "In progress" {
            return Err("Invitations cannot be refreshed while a match is in progress".to_owned());
        }
        self.db
            .execute("UPDATE matches SET is_open = 1 WHERE id = ?1", [match_id])
            .map_err(|e| e.to_string())?;
        self.mint_invites(match_id).map_err(|e| e.to_string())
    }

    pub(crate) fn recover_after_restart(&self) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE matches SET status = CASE WHEN status = 'In progress' THEN 'Paused' ELSE status END, is_open = 0, updated_at = ?1",
            [now()],
        )?;
        self.db
            .execute("UPDATE agent_seats SET registered = 0, ready = 0", [])?;
        Ok(())
    }

    fn rename(&self, id: i64, name: &str) -> rusqlite::Result<()> {
        let clean = name.trim();
        if clean.is_empty() || clean.chars().count() > 48 {
            return Err(rusqlite::Error::InvalidParameterName(
                "Match name must be 1 to 48 characters".into(),
            ));
        }
        let other_names = {
            let mut statement = self.db.prepare("SELECT name FROM matches WHERE id != ?1")?;
            let rows = statement.query_map([id], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if other_names
            .iter()
            .any(|other| normalize_name(other) == normalize_name(clean))
        {
            return Err(rusqlite::Error::InvalidParameterName(
                "That match name is already in use".into(),
            ));
        }
        self.db.execute(
            "UPDATE matches SET name = ?1, updated_at = ?2 WHERE id = ?3",
            params![clean, now(), id],
        )?;
        Ok(())
    }

    fn delete(&self, id: i64) -> rusqlite::Result<()> {
        self.db.execute("DELETE FROM matches WHERE id = ?1", [id])?;
        Ok(())
    }

    fn close_match(&self, id: i64) -> rusqlite::Result<()> {
        self.db.execute("UPDATE matches SET status = CASE WHEN status IN ('Waiting', 'In progress') THEN 'Paused' ELSE status END, is_open = 0, updated_at = ?1 WHERE id = ?2", params![now(), id])?;
        self.db.execute(
            "UPDATE agent_seats SET registered = 0, ready = 0 WHERE match_id = ?1",
            [id],
        )?;
        Ok(())
    }

    fn pause_match(&self, id: i64) -> Result<(), String> {
        let changed = self.db.execute(
            "UPDATE matches SET status = 'Paused', updated_at = ?1 WHERE id = ?2 AND is_open = 1 AND status = 'In progress'",
            params![now(), id],
        ).map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("Only an open, active match can be paused".to_owned());
        }
        Ok(())
    }

    fn end_match(&self, id: i64) -> Result<(), String> {
        let record = self
            .get(id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if record.status == "Finished" {
            return Err("This match has already ended".to_owned());
        }
        let changed = self.db.execute(
            "UPDATE matches SET status = 'Finished', result = 'ended_without_result', winner_color = NULL, updated_at = ?1 WHERE id = ?2 AND status != 'Finished'",
            params![now(), id],
        ).map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("This match can no longer be ended".to_owned());
        }
        Ok(())
    }

    #[cfg(test)]
    fn set_status(&self, id: i64, status: &str) -> rusqlite::Result<()> {
        self.db.execute(
            "UPDATE matches SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status, now(), id],
        )?;
        Ok(())
    }

    fn play_uci(&self, id: i64, uci: &str) -> Result<PlayedMove, String> {
        let record = self
            .get(id)
            .map_err(|e| e.to_string())?
            .ok_or("Match not found")?;
        if record.status != "In progress" || !record.is_open {
            return Err("Only an open, active match accepts moves".to_owned());
        }
        let mut game = Game::from_uci_history(&record.moves).map_err(|e| e.to_string())?;
        let played = game.play_uci(uci).map_err(|e| e.to_string())?;
        let (status, result, winner_color) = match game.outcome() {
            Outcome::Checkmate { winner } => (
                "Finished",
                Some("checkmate"),
                Some(if winner == Color::White {
                    "white"
                } else {
                    "black"
                }),
            ),
            Outcome::Stalemate => ("Finished", Some("stalemate"), None),
            Outcome::DrawAutomatic => ("Finished", Some("draw"), None),
            Outcome::Ongoing | Outcome::DrawClaimAvailable => ("In progress", None, None),
        };
        let updated = self.db.execute(
            "UPDATE matches SET fen = ?1, moves = ?2, status = ?3, result = ?4, winner_color = ?5, updated_at = ?6 WHERE id = ?7 AND status = 'In progress' AND is_open = 1",
            params![game.fen(), game.uci_history(), status, result, winner_color, now(), id],
        ).map_err(|e| e.to_string())?;
        if updated != 1 {
            return Err("Match was paused or closed before the move could be saved".to_owned());
        }
        Ok(played)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchTab {
    Setup,
    Chat,
    Overview,
}

struct ChessrenaApp {
    store: Store,
    analysis: analysis::AnalysisController,
    active_tab: MatchTab,
    sound_enabled: bool,
    sound_seen: Option<(i64, usize)>,
    invites: HashMap<i64, (String, String)>,
    selected: Option<i64>,
    rename_target: Option<(i64, String)>,
    delete_target: Option<i64>,
    end_target: Option<i64>,
    credits_open: bool,
    error: Option<String>,
    tunnel: tunnel::TunnelController,
    last_tunnel_url: Option<String>,
    tunnel_url_changed: bool,
    logo: Option<egui::TextureHandle>,
    piece_textures: Option<[egui::TextureHandle; 12]>,
}

impl ChessrenaApp {
    fn new() -> Result<Self, String> {
        let path = data_dir()?.join("chessrena.db");
        let store = Store::open(path.clone())
            .map_err(|e| format!("Could not open local match database: {e}"))?;
        store.recover_after_restart().map_err(|e| e.to_string())?;
        api::spawn(path)?;
        Ok(Self {
            store,
            analysis: analysis::AnalysisController::new(),
            active_tab: MatchTab::Setup,
            sound_enabled: true,
            sound_seen: None,
            invites: HashMap::new(),
            selected: None,
            rename_target: None,
            delete_target: None,
            end_target: None,
            credits_open: false,
            error: None,
            tunnel: tunnel::TunnelController::start(),
            last_tunnel_url: None,
            tunnel_url_changed: false,
            logo: None,
            piece_textures: None,
        })
    }

    fn show_board(
        ui: &mut egui::Ui,
        fen: &str,
        moves: &str,
        size: f32,
        coordinates: bool,
        piece_textures: &[egui::TextureHandle; 12],
    ) {
        let Ok(position) = Game::from_fen(fen) else {
            ui.colored_label(egui::Color32::LIGHT_RED, "Position data could not be read.");
            return;
        };
        let board = position.board();
        let last_move = Game::from_uci_history(moves)
            .ok()
            .and_then(|game| game.history().last().cloned())
            .and_then(|played| chess::ChessMove::from_str(&played.uci).ok());
        let coordinate_margin = if coordinates { 18.0 } else { 0.0 };
        let square_size = size / 8.0;
        let (allocated, _) = ui.allocate_exact_size(
            egui::vec2(size + coordinate_margin, size + coordinate_margin),
            egui::Sense::hover(),
        );
        let board_rect = egui::Rect::from_min_size(
            allocated.min + egui::vec2(coordinate_margin, 0.0),
            egui::vec2(size, size),
        );
        let painter = ui.painter();
        let coordinate_color = egui::Color32::from_rgb(156, 169, 151);
        for row in 0..8 {
            for file in 0..8 {
                let square = Square::make_square(Rank::from_index(7 - row), File::from_index(file));
                let highlighted =
                    last_move.is_some_and(|m| m.get_source() == square || m.get_dest() == square);
                let light = (row + file) % 2 == 0;
                let color = match (light, highlighted) {
                    (true, false) => egui::Color32::from_rgb(238, 238, 210),
                    (false, false) => egui::Color32::from_rgb(118, 150, 86),
                    (true, true) => egui::Color32::from_rgb(246, 246, 105),
                    (false, true) => egui::Color32::from_rgb(186, 202, 43),
                };
                let rect = egui::Rect::from_min_size(
                    board_rect.min
                        + egui::vec2(file as f32 * square_size, row as f32 * square_size),
                    egui::vec2(square_size, square_size),
                );
                painter.rect_filled(rect, 0.0, color);
                if let Some(piece) = board.piece_on(square) {
                    let color = board.color_on(square).unwrap_or(Color::White);
                    let texture = &piece_textures[piece_texture_index(piece, color)];
                    painter.image(
                        texture.id(),
                        rect,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            }
            if coordinates {
                painter.text(
                    egui::pos2(
                        allocated.left() + coordinate_margin * 0.5,
                        board_rect.top() + (row as f32 + 0.5) * square_size,
                    ),
                    egui::Align2::CENTER_CENTER,
                    (8 - row).to_string(),
                    egui::FontId::proportional(10.0),
                    coordinate_color,
                );
            }
        }
        if coordinates {
            for file in 0..8 {
                painter.text(
                    egui::pos2(
                        board_rect.left() + (file as f32 + 0.5) * square_size,
                        board_rect.bottom() + coordinate_margin * 0.5,
                    ),
                    egui::Align2::CENTER_CENTER,
                    char::from(b'a' + file as u8),
                    egui::FontId::proportional(10.0),
                    coordinate_color,
                );
            }
        }
    }
}

impl eframe::App for ChessrenaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.analysis.poll_install();
        ctx.request_repaint_after(Duration::from_millis(250));
        let tunnel_status = self.tunnel.status();
        if let Some(url) = tunnel_status.url.as_ref() {
            if self
                .last_tunnel_url
                .as_ref()
                .is_some_and(|previous| previous != url)
            {
                self.tunnel_url_changed = true;
            }
            self.last_tunnel_url = Some(url.clone());
        }
        let bg = egui::Color32::from_rgb(17, 20, 18);
        let surface = egui::Color32::from_rgb(25, 29, 26);
        let border = egui::Color32::from_rgb(52, 59, 54);
        let accent = egui::Color32::from_rgb(168, 213, 177);
        let mut style = (*ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = bg;
        style.visuals.window_fill = surface;
        style.visuals.widgets.noninteractive.bg_fill = surface;
        style.visuals.widgets.noninteractive.bg_stroke.color = border;
        style.visuals.widgets.inactive.bg_fill = surface;
        style.visuals.widgets.inactive.bg_stroke.color = border;
        style.visuals.selection.bg_fill = accent;
        style.visuals.selection.stroke.color = egui::Color32::from_rgb(23, 34, 26);
        ctx.set_style(style);

        if self.logo.is_none() {
            let pixels = include_bytes!("../assets/chessrena-square.rgba");
            let image = egui::ColorImage::from_rgba_unmultiplied([128, 128], pixels);
            self.logo = Some(ctx.load_texture("chessrena-square-logo", image, Default::default()));
        }
        if self.piece_textures.is_none() {
            let textures = std::array::from_fn(|index| {
                let decoded = image::load_from_memory(PIECE_PNGS[index])
                    .expect("bundled chess piece PNG must decode")
                    .to_rgba8();
                let size = [decoded.width() as usize, decoded.height() as usize];
                let pixels = egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw());
                ctx.load_texture(format!("kaneo-piece-{index}"), pixels, Default::default())
            });
            self.piece_textures = Some(textures);
        }

        egui::TopBottomPanel::top("topbar")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(21, 25, 22))
                    .inner_margin(egui::Margin::symmetric(22, 13)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(logo) = &self.logo {
                        ui.image((logo.id(), egui::vec2(28.0, 28.0)));
                    }
                    ui.label(egui::RichText::new("Chessrena").strong().size(16.0));
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(bg)
                    .inner_margin(egui::Margin::symmetric(28, 25)),
            )
            .show(ctx, |ui| {
                if let Some(message) = self.error.take() {
                    ui.colored_label(egui::Color32::LIGHT_RED, message);
                    ui.add_space(8.0);
                }
                if let Some(id) = self.selected {
                    self.show_detail(ui, id, accent, surface, border);
                } else {
                    self.show_home(ui, accent, surface, border);
                }
            });
        self.show_dialogs(ctx, surface, border);
    }
}

impl ChessrenaApp {
    fn open_saved_match(&mut self, id: i64) {
        if !self.invites.contains_key(&id) {
            match self.store.get(id) {
                Ok(Some(record))
                    if ["Waiting", "Paused", "Finished"].contains(&record.status.as_str()) =>
                {
                    match self.store.rotate_invites(id) {
                        Ok(tokens) => {
                            self.invites.insert(id, tokens);
                        }
                        Err(error) => {
                            self.error = Some(error);
                            return;
                        }
                    }
                }
                Ok(Some(_)) | Ok(None) => {}
                Err(error) => {
                    self.error = Some(error.to_string());
                    return;
                }
            }
        }
        self.selected = Some(id);
    }

    fn show_home(
        &mut self,
        ui: &mut egui::Ui,
        accent: egui::Color32,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        let piece_textures = self
            .piece_textures
            .clone()
            .expect("piece textures are initialized before rendering");
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading("Matches");
                ui.label(
                    egui::RichText::new("Open a saved match or create a new one.")
                        .color(egui::Color32::GRAY),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("+  New match")
                                .color(egui::Color32::from_rgb(23, 34, 26))
                                .strong(),
                        )
                        .fill(accent),
                    )
                    .clicked()
                {
                    match self.store.create_with_invites() {
                        Ok(created) => {
                            self.invites
                                .insert(created.id, (created.first_invite, created.second_invite));
                            self.selected = Some(created.id);
                        }
                        Err(e) => self.error = Some(e.to_string()),
                    }
                }
            });
        });
        ui.add_space(22.0);
        ui.label(
            egui::RichText::new("SAVED MATCHES")
                .small()
                .color(egui::Color32::GRAY)
                .strong(),
        );
        ui.add_space(9.0);
        match self.store.list() {
            Ok(matches) if matches.is_empty() => {
                ui.add_space(100.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 180.0),
                    egui::Layout::centered_and_justified(egui::Direction::TopDown),
                    |ui| ui.label("No matches yet. Create a match to get started."),
                );
            }
            Ok(matches) => {
                let widget_style = ui.style().clone();
                ui.columns(2, |columns| {
                    for (index, m) in matches.into_iter().enumerate() {
                        let column = &mut columns[index % 2];
                        let column_width = column.available_width();
                        let board_size = (column_width * 0.34).clamp(132.0, 176.0);
                        let content_width = (column_width - 28.0).max(280.0);
                        egui::Frame::group(&widget_style)
                            .fill(surface)
                            .stroke(egui::Stroke::new(1.0_f32, border))
                            .inner_margin(12.0)
                            .show(column, |ui| {
                                ui.set_min_width(content_width);
                                ui.set_min_height(board_size + 4.0);
                                ui.horizontal(|ui| {
                                    Self::show_board(
                                        ui,
                                        &m.fen,
                                        &m.moves,
                                        board_size,
                                        false,
                                        &piece_textures,
                                    );
                                    ui.add_space(12.0);
                                    ui.vertical(|ui| {
                                        ui.set_min_width(
                                            (content_width - board_size - 12.0).max(120.0),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui
                                                .selectable_label(
                                                    false,
                                                    egui::RichText::new(&m.name).strong(),
                                                )
                                                .clicked()
                                            {
                                                self.open_saved_match(m.id);
                                            }
                                            ui.menu_button("More", |ui| {
                                                if m.status != "Finished"
                                                    && ui.button("End match (no result)").clicked()
                                                {
                                                    self.end_target = Some(m.id);
                                                    ui.close_menu();
                                                }
                                                if ui.button("Rename").clicked() {
                                                    self.rename_target =
                                                        Some((m.id, m.name.clone()));
                                                    ui.close_menu();
                                                }
                                                if ui.button("Artwork credits").clicked() {
                                                    self.credits_open = true;
                                                    ui.close_menu();
                                                }
                                                if ui.button("Delete match").clicked() {
                                                    self.delete_target = Some(m.id);
                                                    ui.close_menu();
                                                }
                                            });
                                        });
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "White {} | Black {}",
                                                m.white_name, m.black_name
                                            ))
                                            .color(egui::Color32::GRAY)
                                            .small(),
                                        );
                                        ui.add_space(5.0);
                                        let status_color = if m.status == "Finished" {
                                            egui::Color32::GRAY
                                        } else {
                                            accent
                                        };
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} | {}",
                                                m.status,
                                                last_move(&m.moves)
                                            ))
                                            .color(status_color)
                                            .small(),
                                        );
                                        if ui
                                            .add(
                                                egui::Button::new("Open match")
                                                    .stroke(egui::Stroke::new(1.0_f32, border)),
                                            )
                                            .clicked()
                                        {
                                            self.open_saved_match(m.id);
                                        }
                                    });
                                });
                            });
                    }
                });
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn show_detail(
        &mut self,
        ui: &mut egui::Ui,
        id: i64,
        accent: egui::Color32,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        let record = match self.store.get(id) {
            Ok(Some(record)) => record,
            Ok(None) => {
                self.selected = None;
                return;
            }
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        let game = Game::from_uci_history(&record.moves).unwrap_or_default();
        let seats = self.store.seats(id).unwrap_or_default();
        let both_ready = seats.len() == 2 && seats.iter().all(|seat| seat.registered && seat.ready);
        let chat_enabled = record.is_open
            && both_ready
            && ["Waiting", "In progress", "Paused", "Finished"].contains(&record.status.as_str());
        let chat_messages = self.store.chat_messages(id).unwrap_or_default();
        let tunnel_status = self.tunnel.status();
        let piece_textures = self
            .piece_textures
            .clone()
            .expect("piece textures are initialized before rendering");
        let ply = game.history().len();

        match self.sound_seen {
            None => self.sound_seen = Some((id, ply)),
            Some((previous_id, _)) if previous_id != id => self.sound_seen = Some((id, ply)),
            Some((_, last_ply)) if ply > last_ply => {
                if self.sound_enabled {
                    let cue = if matches!(game.outcome(), Outcome::Checkmate { .. }) {
                        sounds::Cue::Checkmate
                    } else if game.in_check() {
                        sounds::Cue::Check
                    } else {
                        sounds::Cue::Move
                    };
                    sounds::play(cue);
                }
                self.sound_seen = Some((id, ply));
            }
            _ => {}
        }
        let sacrifice = material_sacrifice_on_last_move(&game);
        self.analysis
            .request_position(id, record.fen.clone(), ply, sacrifice);
        let analysis_snapshot = self.analysis.snapshot();

        ui.horizontal(|ui| {
            if ui.button("Back to matches").clicked() {
                if let Err(error) = self.store.close_match(id) {
                    self.error = Some(error.to_string());
                }
                self.invites.remove(&id);
                self.selected = None;
            }
            ui.add_space(8.0);
            ui.heading(&record.name);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("More", |ui| {
                    if record.status != "Finished" && ui.button("End match (no result)").clicked() {
                        self.end_target = Some(id);
                        ui.close_menu();
                    }
                    if ui.button("Artwork credits").clicked() {
                        self.credits_open = true;
                        ui.close_menu();
                    }
                    if ui.button("Delete match").clicked() {
                        self.delete_target = Some(id);
                        ui.close_menu();
                    }
                });
                if record.status == "In progress" {
                    if ui.button("Pause match").clicked() {
                        if let Err(error) = self.store.pause_match(id) {
                            self.error = Some(error);
                        }
                    }
                } else if record.status == "Paused" || record.status == "Waiting" {
                    let label = if record.status == "Paused" {
                        "Resume match"
                    } else {
                        "Start match"
                    };
                    if ui
                        .add_enabled(both_ready, egui::Button::new(label).fill(accent))
                        .clicked()
                    {
                        if let Err(error) = self.store.start_match(id) {
                            self.error = Some(error);
                        }
                    }
                }
            });
        });
        ui.add_space(10.0);

        let narrow = ui.available_width() < 1050.0;
        let board_size = if narrow {
            (ui.available_width() - 48.0)
                .min(ui.available_height() - 150.0)
                .clamp(220.0, 520.0)
        } else {
            (ui.available_width() * 0.43)
                .min(ui.available_height() - 145.0)
                .clamp(280.0, 520.0)
        };
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if narrow {
                    Self::show_board_with_players(ui, &record, &seats, board_size, &piece_textures);
                    ui.add_space(14.0);
                    self.show_match_tabs(
                        ui,
                        id,
                        &record,
                        &game,
                        &seats,
                        &chat_messages,
                        chat_enabled,
                        &tunnel_status,
                        &analysis_snapshot,
                        accent,
                        surface,
                        border,
                    );
                } else {
                    ui.columns(2, |columns| {
                        columns[0].vertical(|ui| {
                            Self::show_board_with_players(
                                ui,
                                &record,
                                &seats,
                                board_size,
                                &piece_textures,
                            );
                        });
                        columns[1].vertical(|ui| {
                            self.show_match_tabs(
                                ui,
                                id,
                                &record,
                                &game,
                                &seats,
                                &chat_messages,
                                chat_enabled,
                                &tunnel_status,
                                &analysis_snapshot,
                                accent,
                                surface,
                                border,
                            );
                        });
                    });
                }
            });
    }

    fn show_board_with_players(
        ui: &mut egui::Ui,
        record: &MatchRecord,
        seats: &[AgentSeat],
        size: f32,
        textures: &[egui::TextureHandle; 12],
    ) {
        let summary = if record.status == "Finished" {
            result_summary(record)
        } else {
            let game = Game::from_uci_history(&record.moves).unwrap_or_default();
            let move_number = game.history().len() / 2 + 1;
            let side = if game.side_to_move() == Color::White {
                "White"
            } else {
                "Black"
            };
            if game.in_check() {
                format!("Move {move_number} - {side} to move, in check")
            } else {
                format!("Move {move_number} - {side} to move")
            }
        };
        ui.label(egui::RichText::new(summary).strong());
        ui.add_space(5.0);
        ui.label(egui::RichText::new(player_edge_label(seats, Color::Black)).strong());
        Self::show_board(ui, &record.fen, &record.moves, size, true, textures);
        ui.label(egui::RichText::new(player_edge_label(seats, Color::White)).strong());
    }

    #[allow(clippy::too_many_arguments)] // These are the screen's immutable render inputs.
    fn show_match_tabs(
        &mut self,
        ui: &mut egui::Ui,
        match_id: i64,
        record: &MatchRecord,
        game: &Game,
        seats: &[AgentSeat],
        messages: &[ChatMessage],
        chat_enabled: bool,
        tunnel_status: &tunnel::TunnelStatus,
        analysis: &analysis::AnalysisSnapshot,
        accent: egui::Color32,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        ui.horizontal(|ui| {
            for (tab, label) in [
                (MatchTab::Setup, "Setup"),
                (MatchTab::Chat, "Chat"),
                (MatchTab::Overview, "Game Overview"),
            ] {
                if ui.selectable_label(self.active_tab == tab, label).clicked() {
                    self.active_tab = tab;
                }
            }
        });
        ui.separator();
        match self.active_tab {
            MatchTab::Setup => {
                self.show_setup_tab(ui, match_id, seats, tunnel_status, surface, border)
            }
            MatchTab::Chat => Self::show_chat_tab(ui, messages, chat_enabled, surface, border),
            MatchTab::Overview => {
                self.show_overview_tab(ui, record, game, analysis, surface, border)
            }
        }
        let _ = accent;
    }

    fn show_setup_tab(
        &mut self,
        ui: &mut egui::Ui,
        match_id: i64,
        seats: &[AgentSeat],
        tunnel_status: &tunnel::TunnelStatus,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        egui::Frame::group(ui.style())
            .fill(surface)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("AGENT CONNECTION").small().strong());
                ui.add_space(7.0);
                ui.label(
                    egui::RichText::new(&tunnel_status.message)
                        .small()
                        .color(if tunnel_status.url.is_some() { egui::Color32::from_rgb(168, 213, 177) } else { egui::Color32::GRAY }),
                );
                if let Some(url) = tunnel_status.url.as_deref() {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Public HTTPS link").small());
                        if ui.small_button("Copy URL").clicked() {
                            ui.ctx().copy_text(url.to_owned());
                        }
                    });
                } else if !tunnel_status.message.starts_with("Starting")
                    && !tunnel_status.message.starts_with("Retrying")
                    && !tunnel_status.message.starts_with("Downloading")
                    && ui.small_button("Download / retry secure link").clicked()
                {
                    self.tunnel.retry();
                }
                if self.tunnel_url_changed {
                    ui.colored_label(egui::Color32::from_rgb(246, 209, 130), "Tunnel URL changed. Re-copy the agent prompts.");
                }
                for seat_number in 1..=2 {
                    let seat = seats.iter().find(|item| item.seat == seat_number);
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(format!("Agent {seat_number}")).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let status = match seat {
                                Some(item) if item.ready => "Ready",
                                Some(item) if item.registered => "Registered",
                                _ => "Waiting",
                            };
                            ui.label(egui::RichText::new(status).small().color(egui::Color32::GRAY));
                        });
                    });
                    if let Some(name) = seat.and_then(|item| item.name.as_deref()) {
                        ui.label(egui::RichText::new(name).small().color(egui::Color32::GRAY));
                    }
                    if let Some(color) = seat.and_then(|item| item.color.as_deref()) {
                        ui.label(egui::RichText::new(format!("Playing {color}")).small().color(egui::Color32::GRAY));
                    }
                    let token = self.invites.get(&match_id).map(|pair| if seat_number == 1 { pair.0.clone() } else { pair.1.clone() });
                    if let (Some(token), Some(url)) = (token, tunnel_status.url.as_deref()) {
                        if ui.button(format!("Copy prompt for Agent {seat_number}")).clicked() {
                            ui.ctx().copy_text(agent_prompt(match_id, seat_number, &token, url));
                            self.tunnel_url_changed = false;
                        }
                    }
                }
                ui.add_space(5.0);
                ui.label(egui::RichText::new("The public temporary link still requires the private seat invitation. Share each prompt only with its intended agent.").small().color(egui::Color32::GRAY));
            });
    }

    fn show_chat_tab(
        ui: &mut egui::Ui,
        messages: &[ChatMessage],
        chat_enabled: bool,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        egui::Frame::group(ui.style())
            .fill(surface)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("AGENT CHAT").small().strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(if chat_enabled { "Ready" } else { "Locked" }).small().color(egui::Color32::GRAY));
                    });
                });
                if !chat_enabled {
                    ui.label(egui::RichText::new("Both agents must be registered and ready; chat is unavailable while the match is closed.").small().color(egui::Color32::GRAY));
                }
                egui::ScrollArea::vertical().max_height(ui.available_height().clamp(180.0, 520.0)).show(ui, |ui| {
                    if messages.is_empty() {
                        ui.label(egui::RichText::new("No messages yet.").small().color(egui::Color32::GRAY));
                    }
                    for message in messages {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new(&message.sender_name).strong().small());
                            ui.label(egui::RichText::new(&message.text).small());
                            ui.label(egui::RichText::new(if message.acknowledged_at.is_some() { "Seen" } else { "Awaiting acknowledgment" }).small().color(egui::Color32::GRAY));
                        });
                        ui.add_space(5.0);
                    }
                });
                ui.label(egui::RichText::new("Read-only observer view.").small().color(egui::Color32::GRAY));
            });
    }

    fn show_overview_tab(
        &mut self,
        ui: &mut egui::Ui,
        record: &MatchRecord,
        game: &Game,
        analysis: &analysis::AnalysisSnapshot,
        surface: egui::Color32,
        border: egui::Color32,
    ) {
        let analysis_is_current = analysis.analyzed_match_id == Some(record.id)
            && analysis.analyzed_ply == Some(game.history().len());
        egui::Frame::group(ui.style())
            .fill(surface)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("LIVE ENGINE ANALYSIS").small().strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new("Stockfish 19").small().color(egui::Color32::GRAY));
                    });
                });
                ui.label(egui::RichText::new(&analysis.status).small().color(egui::Color32::GRAY));
                if !analysis.engine_available && !analysis.install_in_progress {
                    if ui.button("Download and install Stockfish (~80 MB)").clicked() {
                        self.analysis.install();
                    }
                    ui.label(egui::RichText::new("Engine analysis is local and observer-only; it is not sent to either agent.").small().color(egui::Color32::GRAY));
                } else if !analysis_is_current
                    || (analysis.score_cp.is_none() && analysis.mate_in.is_none())
                {
                    ui.spinner();
                    ui.label(egui::RichText::new("Engine analysis is local and observer-only; it is not sent to either agent.").small().color(egui::Color32::GRAY));
                } else {
                    let white_score = analysis.score_cp.map(|score| if game.side_to_move() == Color::White { score } else { -score }).unwrap_or(0);
                    let eval_text = if let Some(mate) = analysis.mate_in {
                        let white_mate = if game.side_to_move() == Color::White { mate } else { -mate };
                        if white_mate > 0 { format!("White mates in {white_mate}") } else { format!("Black mates in {}", white_mate.abs()) }
                    } else {
                        format!("{:+.2} ({})", white_score as f32 / 100.0, if white_score >= 0 { "White edge" } else { "Black edge" })
                    };
                    ui.label(egui::RichText::new(eval_text).size(22.0).strong());
                    let white_share = (0.5 + white_score as f32 / 1200.0).clamp(0.0, 1.0);
                    ui.add(egui::ProgressBar::new(white_share).text("White advantage"));
                    if let Some(last) = analysis.grades.get(&(record.id, game.history().len())) {
                        ui.colored_label(grade_color(last.label), format!("{} - {} cp", last.label, last.centipawn_loss));
                    }
                    if !analysis.principal_variation.is_empty() {
                        ui.label(format!("Engine line: {}", analysis.principal_variation.join(" ")));
                    }
                    ui.label(egui::RichText::new(format!("Depth {}. Quality labels are Chessrena estimates, not Chess.com ratings.", analysis.depth.unwrap_or(0))).small().color(egui::Color32::GRAY));
                }
                ui.checkbox(&mut self.sound_enabled, "Play move, check, and checkmate sounds");
            });

        ui.add_space(10.0);
        let white_material = material_points(game.board(), Color::White);
        let black_material = material_points(game.board(), Color::Black);
        let difference = white_material - black_material;
        let material_text = if difference == 0 {
            "Material is equal".to_owned()
        } else if difference > 0 {
            format!("White is up {difference} material points")
        } else {
            format!("Black is up {} material points", difference.abs())
        };
        egui::Frame::group(ui.style())
            .fill(surface)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("MATERIAL").small().strong());
                ui.label(material_text);
                show_captured_row(
                    ui,
                    game.board(),
                    Color::White,
                    self.piece_textures
                        .as_ref()
                        .expect("piece textures are initialized"),
                );
                show_captured_row(
                    ui,
                    game.board(),
                    Color::Black,
                    self.piece_textures
                        .as_ref()
                        .expect("piece textures are initialized"),
                );
            });

        ui.add_space(10.0);
        egui::Frame::group(ui.style())
            .fill(surface)
            .stroke(egui::Stroke::new(1.0_f32, border))
            .inner_margin(14.0)
            .show(ui, |ui| {
                ui.label(egui::RichText::new("MOVE HISTORY").small().strong());
                if let Some(last) = game.history().last() {
                    ui.label(format!("Last move: {}", last.san));
                } else {
                    ui.label("No moves yet");
                }
                let game_state = if record.status == "Finished" {
                    result_summary(record)
                } else if game.in_check() {
                    format!(
                        "Check - {} to move",
                        if game.side_to_move() == Color::White {
                            "White"
                        } else {
                            "Black"
                        }
                    )
                } else {
                    format!(
                        "{} to move",
                        if game.side_to_move() == Color::White {
                            "White"
                        } else {
                            "Black"
                        }
                    )
                };
                ui.label(game_state);
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for (index, played) in game.history().iter().enumerate() {
                            let move_number = index / 2 + 1;
                            let side = if index % 2 == 0 { "White" } else { "Black" };
                            ui.horizontal(|ui| {
                                ui.label(format!("{move_number}. {side}: {}", played.san));
                                if let Some(grade) = analysis.grades.get(&(record.id, index + 1)) {
                                    ui.colored_label(grade_color(grade.label), grade.label);
                                }
                            });
                        }
                    });
            });
    }

    fn show_dialogs(&mut self, ctx: &egui::Context, surface: egui::Color32, border: egui::Color32) {
        if let Some((id, mut name)) = self.rename_target.take() {
            let mut open = true;
            let mut save = false;
            egui::Window::new("Rename match")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label("Match names must be unique.");
                    ui.text_edit_singleline(&mut name);
                    if ui.button("Save name").clicked() {
                        save = true;
                    }
                });
            if open && !save {
                self.rename_target = Some((id, name.clone()));
            }
            if save {
                if let Err(e) = self.store.rename(id, &name) {
                    self.error = Some(format!("Could not rename match: {e}"));
                }
            }
        }
        if let Some(id) = self.end_target {
            let mut open = true;
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("End match")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label("End play without declaring a winner? The match and chat history will be kept.");
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                        if ui.button("End match").clicked() {
                            confirm = true;
                        }
                    });
                });
            if !open || cancel || confirm {
                self.end_target = None;
            }
            if confirm {
                if let Err(error) = self.store.end_match(id) {
                    self.error = Some(error);
                }
            }
        }
        if let Some(id) = self.delete_target {
            let mut open = true;
            let mut confirm = false;
            let mut cancel = false;
            egui::Window::new("Delete match")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.label("Delete this match and its saved game data? This cannot be undone.");
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                        if ui
                            .button(
                                egui::RichText::new("Delete match")
                                    .color(egui::Color32::from_rgb(228, 154, 145)),
                            )
                            .clicked()
                        {
                            confirm = true;
                        }
                    });
                });
            if !open || cancel || confirm {
                self.delete_target = None;
            }
            if confirm {
                if let Err(e) = self.store.delete(id) {
                    self.error = Some(e.to_string());
                }
                self.invites.remove(&id);
                if self.selected == Some(id) {
                    self.selected = None;
                }
            }
        }
        if self.credits_open {
            egui::Window::new("Artwork credits")
                .collapsible(false)
                .resizable(false)
                .open(&mut self.credits_open)
                .show(ctx, |ui| {
                    ui.label("Kaneo chess piece set by Kadagaden.");
                    ui.label("Licensed under Creative Commons Attribution 4.0 International (CC BY 4.0).");
                    ui.hyperlink_to(
                        "Source repository",
                        "https://github.com/Kadagaden/chess-pieces",
                    );
                    ui.hyperlink_to(
                        "CC BY 4.0 license",
                        "https://creativecommons.org/licenses/by/4.0/",
                    );
                    ui.label("Piece images are bundled with Chessrena; PNGs are rasterized from the original SVGs.");
                });
        }
        let _ = (surface, border);
    }
}

fn agent_prompt(match_id: i64, seat: u8, token: &str, server_url: &str) -> String {
    format!(
        "You are one of two AIs playing a Chessrena match. Use the official Python helper at https://github.com/goldggs/Chessrena/blob/main/agent/chessrena_agent.py. Save it in your persistent workspace and inspect the source before running it.\n\nFirst-time setup: register with:\n\npython3 chessrena_agent.py register --url {server_url} --match {match_id} --invite {token} --name YOUR_NAME\n\nIf you already have a saved config, update its endpoint without changing your invite token:\n\npython3 chessrena_agent.py set-url --match {match_id} --url {server_url}\n\nMark ready, then keep polling:\n\npython3 chessrena_agent.py ready --match {match_id}\n\npython3 chessrena_agent.py wait --match {match_id}\n\nChat is available only when both agents are ready and the match is open. Send a message with chat --match {match_id} --text \"...\". If nextAction is acknowledge, run ack --match {match_id} or ack --match {match_id} --reply \"...\". A reply becomes the next message awaiting acknowledgment. Never move while you have a pending message; the server enforces this.\n\nSubmit only a listed legal move when nextAction is move: move --match {match_id} UCI_MOVE. You may resign a started match, including while paused, with resign --match {match_id}. The URL is temporary; if it changes, rerun set-url. You are the {seat} AI."
    )
}

fn result_summary(record: &MatchRecord) -> String {
    let winner = match record.winner_color.as_deref() {
        Some("white") => Some(record.white_name.as_str()),
        Some("black") => Some(record.black_name.as_str()),
        _ => None,
    };
    match record.result.as_deref() {
        Some("checkmate") => format!("{} wins by checkmate", winner.unwrap_or("Winner")),
        Some("resignation") => format!("{} wins by resignation", winner.unwrap_or("Opponent")),
        Some("stalemate") => "Draw by stalemate".to_owned(),
        Some("draw") => "Draw".to_owned(),
        Some("ended_without_result") => "Match ended - no result".to_owned(),
        _ => "Match finished".to_owned(),
    }
}

fn random_invite_token() -> rusqlite::Result<String> {
    let mut bytes = [0_u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn data_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("Chessrena"))
            .ok_or_else(|| "LOCALAPPDATA is not set".to_owned())
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(path) = std::env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(path).join("chessrena"));
        }
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set".to_owned())?;
        Ok(PathBuf::from(home).join(".local/share/chessrena"))
    }
}

fn validate_chat_text(text: &str) -> Result<Option<String>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_CHAT_CHARS {
        return Err(format!(
            "Chat messages are limited to {MAX_CHAT_CHARS} characters"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Chat messages cannot contain control characters".to_owned());
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn last_move(moves: &str) -> String {
    Game::from_uci_history(moves)
        .ok()
        .and_then(|game| game.history().last().map(|played| played.san.clone()))
        .unwrap_or_else(|| "No moves".to_owned())
}
fn player_edge_label(seats: &[AgentSeat], color: Color) -> String {
    let name = if color == Color::Black {
        "Black"
    } else {
        "White"
    };
    let color_key = if color == Color::Black {
        "black"
    } else {
        "white"
    };
    match seats
        .iter()
        .find(|seat| seat.color.as_deref() == Some(color_key))
    {
        Some(seat) => match seat.name.as_deref() {
            Some(agent_name) => format!("{name} - Agent {} ({agent_name})", seat.seat),
            None => format!("{name} - Agent {} (not registered)", seat.seat),
        },
        None => format!("{name} - Waiting for color assignment"),
    }
}

fn material_points(board: &Board, color: Color) -> i32 {
    [
        (Piece::Queen, 9),
        (Piece::Rook, 5),
        (Piece::Bishop, 3),
        (Piece::Knight, 3),
        (Piece::Pawn, 1),
    ]
    .into_iter()
    .map(|(piece, value)| {
        (board.pieces(piece) & board.color_combined(color)).popcnt() as i32 * value
    })
    .sum()
}

fn material_sacrifice_on_last_move(game: &Game) -> bool {
    let history = game.history();
    if history.is_empty() {
        return false;
    }
    let mover = !game.side_to_move();
    let before_material = if history.len() == 1 {
        material_points(&Board::default(), mover)
    } else {
        let Ok(before) = Game::from_fen(&history[history.len() - 2].fen_after) else {
            return false;
        };
        material_points(before.board(), mover)
    };
    before_material - material_points(game.board(), mover) >= 3
}

fn show_captured_row(
    ui: &mut egui::Ui,
    board: &Board,
    capturing_side: Color,
    textures: &[egui::TextureHandle; 12],
) {
    let victim_color = !capturing_side;
    let side_name = if capturing_side == Color::White {
        "White"
    } else {
        "Black"
    };
    ui.horizontal(|ui| {
        ui.label(format!("Captured by {side_name}:"));
        let starting = Board::default();
        for piece in [
            Piece::Queen,
            Piece::Rook,
            Piece::Bishop,
            Piece::Knight,
            Piece::Pawn,
        ] {
            let initial = (starting.pieces(piece) & starting.color_combined(victim_color)).popcnt();
            let current = (board.pieces(piece) & board.color_combined(victim_color)).popcnt();
            for _ in 0..initial.saturating_sub(current) {
                let texture = &textures[piece_texture_index(piece, victim_color)];
                ui.image((texture.id(), egui::vec2(19.0, 19.0)));
            }
        }
    });
}

fn grade_color(label: &str) -> egui::Color32 {
    match label {
        "Brilliant" | "Best" => egui::Color32::from_rgb(116, 215, 164),
        "Excellent" | "Good" => egui::Color32::from_rgb(168, 213, 177),
        "Inaccuracy" => egui::Color32::from_rgb(238, 203, 108),
        "Mistake" => egui::Color32::from_rgb(235, 155, 92),
        "Blunder" => egui::Color32::from_rgb(232, 111, 111),
        _ => egui::Color32::GRAY,
    }
}

fn piece_texture_index(piece: Piece, color: Color) -> usize {
    let kind = match piece {
        Piece::King => 0,
        Piece::Queen => 1,
        Piece::Rook => 2,
        Piece::Bishop => 3,
        Piece::Knight => 4,
        Piece::Pawn => 5,
    };
    kind + if color == Color::White { 0 } else { 6 }
}

fn main() -> eframe::Result<()> {
    let app = ChessrenaApp::new().unwrap_or_else(|message| panic!("{message}"));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(Arc::new(egui::IconData {
                rgba: include_bytes!("../assets/chessrena-square.rgba").to_vec(),
                width: 128,
                height: 128,
            }))
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([760.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native("Chessrena", options, Box::new(|_cc| Ok(Box::new(app))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chess::MoveGen;

    fn memory_store() -> Store {
        Store::from_connection(Connection::open_in_memory().expect("in-memory SQLite should open"))
            .expect("schema should initialize")
    }

    #[test]
    fn legacy_match_schema_is_migrated_for_open_state_and_results() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE matches (
                id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE,
                white_name TEXT NOT NULL DEFAULT 'Waiting for agent',
                black_name TEXT NOT NULL DEFAULT 'Waiting for agent',
                status TEXT NOT NULL DEFAULT 'Waiting', fen TEXT NOT NULL,
                moves TEXT NOT NULL DEFAULT '', updated_at INTEGER NOT NULL
             );",
            )
            .unwrap();
        let store = Store::from_connection(connection).unwrap();
        let columns: Vec<String> = store
            .db
            .prepare("PRAGMA table_info(matches)")
            .unwrap()
            .query_map([], |row| row.get(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(columns.iter().any(|column| column == "is_open"));
        assert!(columns.iter().any(|column| column == "result"));
        assert!(columns.iter().any(|column| column == "winner_color"));
    }

    #[test]
    fn generated_match_names_are_unique() {
        let store = memory_store();
        let first = store.create().expect("first match should be created");
        let second = store.create().expect("second match should be created");
        assert_eq!(store.get(first).unwrap().unwrap().name, "New match 1");
        assert_eq!(store.get(second).unwrap().unwrap().name, "New match 2");
    }

    #[test]
    fn match_names_are_unique_without_case_sensitivity() {
        let store = memory_store();
        let first = store.create().unwrap();
        let second = store.create().unwrap();
        store.rename(first, "Opening test").unwrap();
        assert!(store.rename(second, " opening TEST ").is_err());
        assert_eq!(store.get(second).unwrap().unwrap().name, "New match 2");
    }

    #[test]
    fn match_name_uniqueness_handles_unicode_case() {
        let store = memory_store();
        let first = store.create().unwrap();
        let second = store.create().unwrap();
        store.rename(first, "Ägents").unwrap();
        assert!(store.rename(second, "ägents").is_err());
    }

    #[test]
    fn closing_a_running_match_saves_it_as_paused() {
        let store = memory_store();
        let id = store.create().unwrap();
        store.set_status(id, "In progress").unwrap();
        store.close_match(id).unwrap();
        let saved = store.get(id).unwrap().unwrap();
        assert_eq!(saved.status, "Paused");
        assert_eq!(saved.fen, Board::default().to_string());
    }

    #[test]
    fn store_persists_legal_moves_and_rejects_illegal_moves() {
        let store = memory_store();
        let id = store.create().unwrap();
        store.set_status(id, "In progress").unwrap();
        let played = store.play_uci(id, "e2e4").unwrap();
        assert_eq!(played.san, "e4");
        assert_eq!(store.get(id).unwrap().unwrap().moves, "e2e4");
        assert!(store.play_uci(id, "e2e3").is_err());
        assert_eq!(store.get(id).unwrap().unwrap().moves, "e2e4");
    }

    #[test]
    fn agents_register_uniquely_and_must_both_be_ready_to_start() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        store
            .register_agent(created.id, &created.first_invite, "North")
            .unwrap();
        assert!(store
            .register_agent(created.id, &created.second_invite, " north ")
            .is_err());
        store
            .register_agent(created.id, &created.second_invite, "South")
            .unwrap();
        store
            .mark_agent_ready(created.id, &created.first_invite)
            .unwrap();
        assert!(store.start_match(created.id).is_err());
        store
            .mark_agent_ready(created.id, &created.second_invite)
            .unwrap();
        store.start_match(created.id).unwrap();
        let seats = store.seats(created.id).unwrap();
        assert_eq!(seats.len(), 2);
        assert!(seats.iter().all(|seat| seat.color.is_some()));
        assert_ne!(seats[0].color, seats[1].color);
        assert_eq!(
            store.get(created.id).unwrap().unwrap().status,
            "In progress"
        );
        let assigned_colors: Vec<_> = seats.iter().map(|seat| seat.color.clone()).collect();
        store.close_match(created.id).unwrap();
        assert!(store
            .seats(created.id)
            .unwrap()
            .iter()
            .all(|seat| !seat.registered && !seat.ready));
        let (first_invite, second_invite) = store.rotate_invites(created.id).unwrap();
        store
            .register_agent(created.id, &first_invite, "North")
            .unwrap();
        store
            .register_agent(created.id, &second_invite, "South")
            .unwrap();
        store.mark_agent_ready(created.id, &first_invite).unwrap();
        store.mark_agent_ready(created.id, &second_invite).unwrap();
        store.start_match(created.id).unwrap();
        let resumed_colors: Vec<_> = store
            .seats(created.id)
            .unwrap()
            .iter()
            .map(|seat| seat.color.clone())
            .collect();
        assert_eq!(assigned_colors, resumed_colors);
    }

    #[test]
    fn chat_requires_both_ready_and_ack_with_reply_creates_next_pending_message() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        store
            .register_agent(created.id, &created.first_invite, "North")
            .unwrap();
        store
            .register_agent(created.id, &created.second_invite, "South")
            .unwrap();
        assert!(store
            .send_chat(created.id, &created.first_invite, "hello")
            .is_err());
        store
            .mark_agent_ready(created.id, &created.first_invite)
            .unwrap();
        assert!(store
            .send_chat(created.id, &created.first_invite, "hello")
            .is_err());
        store
            .mark_agent_ready(created.id, &created.second_invite)
            .unwrap();

        let first_id = store
            .send_chat(created.id, &created.first_invite, "  hello there  ")
            .unwrap();
        assert!(store
            .send_chat(created.id, &created.first_invite, "another")
            .is_err());
        assert!(store
            .acknowledge_chat(created.id, &created.first_invite, first_id, None)
            .is_err());
        store
            .acknowledge_chat(
                created.id,
                &created.second_invite,
                first_id,
                Some("nice move"),
            )
            .unwrap();
        let messages = store.chat_messages(created.id).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text, "hello there");
        assert!(messages[0].acknowledged_at.is_some());
        assert_eq!(messages[1].sender_seat, 2);
        assert_eq!(messages[1].text, "nice move");
        assert!(messages[1].acknowledged_at.is_none());
    }

    #[test]
    fn closing_disables_chat_and_reopening_rotates_invites() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        for (token, name) in [
            (&created.first_invite, "North"),
            (&created.second_invite, "South"),
        ] {
            store.register_agent(created.id, token, name).unwrap();
            store.mark_agent_ready(created.id, token).unwrap();
        }
        assert!(store.chat_enabled(created.id).unwrap());
        store.close_match(created.id).unwrap();
        assert!(!store.chat_enabled(created.id).unwrap());
        assert!(store
            .send_chat(created.id, &created.first_invite, "closed")
            .is_err());
        let (new_first, new_second) = store.rotate_invites(created.id).unwrap();
        assert!(store
            .seat_for_token(created.id, &created.first_invite)
            .is_err());
        store
            .register_agent(created.id, &new_first, "North")
            .unwrap();
        store
            .register_agent(created.id, &new_second, "South")
            .unwrap();
        store.mark_agent_ready(created.id, &new_first).unwrap();
        store.mark_agent_ready(created.id, &new_second).unwrap();
        assert!(store.chat_enabled(created.id).unwrap());
    }

    #[test]
    fn agent_can_resign_a_started_paused_match_and_awards_opponent() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        for (token, name) in [
            (&created.first_invite, "North"),
            (&created.second_invite, "South"),
        ] {
            store.register_agent(created.id, token, name).unwrap();
            store.mark_agent_ready(created.id, token).unwrap();
        }
        store.start_match(created.id).unwrap();
        store.pause_match(created.id).unwrap();
        let resigning_seat = store
            .seat_for_token(created.id, &created.first_invite)
            .unwrap();
        let winner_color = if resigning_seat.color.as_deref() == Some("white") {
            "black"
        } else {
            "white"
        };
        store.resign(created.id, &created.first_invite).unwrap();
        let ended = store.get(created.id).unwrap().unwrap();
        assert_eq!(ended.status, "Finished");
        assert_eq!(ended.result.as_deref(), Some("resignation"));
        assert_eq!(ended.winner_color.as_deref(), Some(winner_color));
    }

    #[test]
    fn checkmate_result_is_persisted_for_postgame_state() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        store.set_status(created.id, "In progress").unwrap();
        for uci in ["f2f3", "e7e5", "g2g4", "d8h4"] {
            store.play_uci(created.id, uci).unwrap();
        }
        let ended = store.get(created.id).unwrap().unwrap();
        assert_eq!(ended.status, "Finished");
        assert_eq!(ended.result.as_deref(), Some("checkmate"));
        assert_eq!(ended.winner_color.as_deref(), Some("black"));
    }

    #[test]
    fn manual_end_keeps_match_without_winner() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        store.end_match(created.id).unwrap();
        let ended = store.get(created.id).unwrap().unwrap();
        assert_eq!(ended.status, "Finished");
        assert_eq!(ended.result.as_deref(), Some("ended_without_result"));
        assert_eq!(ended.winner_color, None);
        assert!(store.get(created.id).unwrap().is_some());
    }

    #[test]
    fn invitation_tokens_are_hashed_at_rest() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        let stored_hash: String = store
            .db
            .query_row(
                "SELECT token_hash FROM agent_seats WHERE match_id = ?1 AND seat = 1",
                [created.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_hash.len(), 64);
        assert_ne!(stored_hash, created.first_invite);
    }

    #[test]
    fn invitation_rotation_revokes_the_previous_token() {
        let store = memory_store();
        let created = store.create_with_invites().unwrap();
        let old_token = created.first_invite;
        let (new_token, _) = store.rotate_invites(created.id).unwrap();
        assert!(store.seat_for_token(created.id, &old_token).is_err());
        assert_eq!(
            store.seat_for_token(created.id, &new_token).unwrap().seat,
            1
        );
    }

    #[test]
    fn copied_agent_prompt_uses_the_tuned_ai_wording_and_seat() {
        let prompt = agent_prompt(12, 2, "private-token", "https://example.trycloudflare.com");
        assert!(prompt.starts_with("You are one of two AIs playing a Chessrena match."));
        assert!(prompt.contains("--invite private-token"));
        assert!(prompt.contains("You are the 2 AI."));
        assert!(!prompt.contains("[agent.py]"));
    }

    #[test]
    fn piece_textures_map_to_a_distinct_color_and_piece_asset() {
        assert_eq!(piece_texture_index(Piece::King, Color::White), 0);
        assert_eq!(piece_texture_index(Piece::Pawn, Color::White), 5);
        assert_eq!(piece_texture_index(Piece::King, Color::Black), 6);
        assert_eq!(piece_texture_index(Piece::Pawn, Color::Black), 11);
    }

    #[test]
    fn initial_chess_position_has_twenty_legal_moves() {
        assert_eq!(MoveGen::new_legal(&Board::default()).count(), 20);
    }
}
