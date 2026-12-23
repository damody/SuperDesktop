//! Badges of packaged applications. Windows keeps them in the notification
//! database of the user, which this reader opens without write access.

use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use shell_provider_protocol::{TaskbarApplicationBadge, TaskbarBadgeGlyph, TaskbarBadgeValue};
use windows::{
    Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    core::w,
};

pub const POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const MAX_BADGES: usize = 256;
const MAX_PAYLOAD_BYTES: usize = 4_096;
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

const OPEN_READONLY: c_int = 1;
const OPEN_URI: c_int = 0x40;
const ROW: c_int = 100;
const DONE: c_int = 101;

#[link(name = "winsqlite3", kind = "raw-dylib")]
unsafe extern "system" {
    fn sqlite3_open_v2(
        name: *const c_char,
        database: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(database: *mut c_void) -> c_int;
    fn sqlite3_busy_timeout(database: *mut c_void, milliseconds: c_int) -> c_int;
    fn sqlite3_prepare_v2(
        database: *mut c_void,
        sql: *const c_char,
        bytes: c_int,
        statement: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_step(statement: *mut c_void) -> c_int;
    fn sqlite3_reset(statement: *mut c_void) -> c_int;
    fn sqlite3_finalize(statement: *mut c_void) -> c_int;
    fn sqlite3_column_blob(statement: *mut c_void, column: c_int) -> *const c_void;
    fn sqlite3_column_bytes(statement: *mut c_void, column: c_int) -> c_int;
    fn sqlite3_column_int64(statement: *mut c_void, column: c_int) -> i64;
}

struct Statement(*mut c_void);

impl Statement {
    fn prepare(database: *mut c_void, sql: &CStr) -> Option<Self> {
        let mut statement = ptr::null_mut();
        // SAFETY: the database is open and the SQL text ends with a zero byte.
        let result = unsafe {
            sqlite3_prepare_v2(database, sql.as_ptr(), -1, &mut statement, ptr::null_mut())
        };
        (result == 0 && !statement.is_null()).then_some(Self(statement))
    }

    fn bytes(&self, column: c_int) -> Vec<u8> {
        // SAFETY: called on a current row; the copy ends before the next step.
        unsafe {
            let data = sqlite3_column_blob(self.0, column);
            let length = sqlite3_column_bytes(self.0, column).max(0) as usize;
            if data.is_null() || length > MAX_PAYLOAD_BYTES {
                return Vec::new();
            }
            std::slice::from_raw_parts(data.cast::<u8>(), length).to_vec()
        }
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        // SAFETY: this value owns the statement.
        unsafe { sqlite3_finalize(self.0) };
    }
}

pub struct BadgeDatabase {
    // Statements must be released before the connection.
    version: Statement,
    badges: Statement,
    seen_version: Option<i64>,
    next_expiry: Option<i64>,
    _connection: Connection,
}

struct Connection(*mut c_void);

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: this value owns the connection.
        unsafe { sqlite3_close(self.0) };
    }
}

impl BadgeDatabase {
    pub fn open() -> Option<Self> {
        let path = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join(r"Microsoft\Windows\Notifications\wpndatabase.db");
        if !path.is_file() {
            return None;
        }
        Self::open_path(path.to_str()?)
    }

    fn open_path(path: &str) -> Option<Self> {
        let name = CString::new(path).ok()?;
        let mut database = ptr::null_mut();
        // SAFETY: valid name and output. SQLite returns a handle to close even
        // when opening fails.
        let (result, connection) = unsafe {
            let result = sqlite3_open_v2(
                name.as_ptr(),
                &mut database,
                OPEN_READONLY | OPEN_URI,
                ptr::null(),
            );
            (result, Connection(database))
        };
        if result != 0 {
            return None;
        }
        // SAFETY: open connection.
        unsafe { sqlite3_busy_timeout(connection.0, 100) };
        Some(Self {
            version: Statement::prepare(connection.0, c"PRAGMA data_version")?,
            badges: Statement::prepare(
                connection.0,
                c"SELECT h.PrimaryId, n.Payload, n.ExpiryTime \
                  FROM Notification n JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
                  WHERE n.Type = 'badge' AND NOT EXISTS (SELECT 1 FROM HandlerSettings s \
                  WHERE s.HandlerId = h.RecordId AND s.SettingKey = 's:badge' AND s.Value = 0) \
                  ORDER BY n.ArrivalTime",
            )?,
            seen_version: None,
            next_expiry: None,
            _connection: connection,
        })
    }

    /// `Ok(None)` means that nothing changed since the last call.
    pub fn poll(&mut self) -> Result<Option<Vec<TaskbarApplicationBadge>>, ()> {
        // SAFETY: the statement belongs to this connection and thread.
        let version = unsafe {
            let version = (sqlite3_step(self.version.0) == ROW)
                .then(|| sqlite3_column_int64(self.version.0, 0));
            sqlite3_reset(self.version.0);
            version
        }
        .ok_or(())?;
        let now = file_time_now();
        if self.seen_version == Some(version) && self.next_expiry.is_none_or(|expiry| now < expiry)
        {
            return Ok(None);
        }
        let mut badges = Vec::<TaskbarApplicationBadge>::new();
        let mut next_expiry = None::<i64>;
        let result = loop {
            // SAFETY: as above.
            let step = unsafe { sqlite3_step(self.badges.0) };
            if step != ROW {
                break step;
            }
            let Ok(application_id) = String::from_utf8(self.badges.bytes(0)) else {
                continue;
            };
            // SAFETY: current row.
            let expiry = unsafe { sqlite3_column_int64(self.badges.0, 2) };
            if expiry > 0 && expiry <= now {
                continue;
            }
            badges.retain(|badge| badge.application_id != application_id);
            if let Some(value) = badge_value(&String::from_utf8_lossy(&self.badges.bytes(1)))
                && !application_id.is_empty()
                && badges.len() < MAX_BADGES
            {
                if expiry > 0 {
                    next_expiry = Some(next_expiry.map_or(expiry, |next| next.min(expiry)));
                }
                badges.push(TaskbarApplicationBadge {
                    application_id,
                    value,
                });
            }
        };
        // SAFETY: as above.
        unsafe { sqlite3_reset(self.badges.0) };
        if result != DONE {
            return Err(());
        }
        self.seen_version = Some(version);
        self.next_expiry = next_expiry;
        Ok(Some(badges))
    }
}

fn file_time_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| (time.as_nanos() / 100) as i64)
        + FILETIME_UNIX_EPOCH
}

/// Reads `<badge value="…"/>`. Zero and "none" remove the badge.
fn badge_value(payload: &str) -> Option<TaskbarBadgeValue> {
    let element = payload.split_once("<badge")?.1.split_once('>')?.0;
    let after = element
        .match_indices("value")
        .filter(|(index, _)| element[..*index].ends_with(char::is_whitespace))
        .find_map(|(index, name)| element[index + name.len()..].trim_start().strip_prefix('='))?
        .trim_start();
    let quote = after.chars().next().filter(|quote| matches!(quote, '"' | '\''))?;
    let value = after[1..].split_once(quote)?.0.trim();
    if let Ok(number) = value.parse::<u32>() {
        return (number > 0).then_some(TaskbarBadgeValue::Number(number));
    }
    Some(TaskbarBadgeValue::Glyph(match value {
        "activity" => TaskbarBadgeGlyph::Activity,
        "alarm" => TaskbarBadgeGlyph::Alarm,
        "alert" => TaskbarBadgeGlyph::Alert,
        "attention" => TaskbarBadgeGlyph::Attention,
        "available" => TaskbarBadgeGlyph::Available,
        "away" => TaskbarBadgeGlyph::Away,
        "busy" => TaskbarBadgeGlyph::Busy,
        "error" => TaskbarBadgeGlyph::Error,
        "newMessage" => TaskbarBadgeGlyph::NewMessage,
        "paused" => TaskbarBadgeGlyph::Paused,
        "playing" => TaskbarBadgeGlyph::Playing,
        "unavailable" => TaskbarBadgeGlyph::Unavailable,
        _ => return None,
    }))
}

/// The "Show badges on taskbar apps" setting. Windows shows them by default.
pub fn badges_enabled() -> bool {
    let mut value = 0_u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: the output matches the requested DWORD.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced"),
            w!("TaskbarBadges"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut bytes),
        )
    };
    result.is_err() || value != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_payload_supports_numbers_and_symbols() {
        assert_eq!(badge_value(r#"<badge value="7"/>"#), Some(TaskbarBadgeValue::Number(7)));
        assert_eq!(
            badge_value("<?xml version='1.0'?><badge version='1' value = 'newMessage' />"),
            Some(TaskbarBadgeValue::Glyph(TaskbarBadgeGlyph::NewMessage))
        );
        for empty in ["", "<badge/>", "<badge value=\"0\"/>", "<badge value=\"none\"/>", "<badge value=7/>"] {
            assert_eq!(badge_value(empty), None, "{empty}");
        }
    }

    #[test]
    fn database_reports_only_live_badges_and_only_changes() {
        #[link(name = "winsqlite3", kind = "raw-dylib")]
        unsafe extern "system" {
            fn sqlite3_exec(
                database: *mut c_void,
                sql: *const c_char,
                callback: *const c_void,
                context: *mut c_void,
                error: *mut *mut c_char,
            ) -> c_int;
        }
        let path = std::env::temp_dir().join(format!("superdesktop-badges-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let name = CString::new(path.to_str().unwrap()).unwrap();
        let mut database = ptr::null_mut();
        // SAFETY: private test database, opened for reading and writing.
        assert_eq!(unsafe { sqlite3_open_v2(name.as_ptr(), &mut database, 6, ptr::null()) }, 0);
        let writer = Connection(database);
        let run = |sql: &CStr| {
            // SAFETY: open test database and static SQL.
            let result = unsafe {
                sqlite3_exec(writer.0, sql.as_ptr(), ptr::null(), ptr::null_mut(), ptr::null_mut())
            };
            assert_eq!(result, 0, "{sql:?}");
        };
        run(c"CREATE TABLE NotificationHandler(RecordId INTEGER PRIMARY KEY, PrimaryId TEXT);
              CREATE TABLE HandlerSettings(HandlerId INT, SettingKey TEXT, Value INT);
              CREATE TABLE Notification(HandlerId INT, Type TEXT, Payload BLOB, ArrivalTime INT, ExpiryTime INT);
              INSERT INTO NotificationHandler VALUES(1,'Mail!App'),(2,'Muted!App'),(3,'Old!App'),(4,'Zero!App');
              INSERT INTO HandlerSettings VALUES(1,'s:badge',1),(2,'s:badge',0);
              INSERT INTO Notification VALUES(1,'badge','<badge value=\"3\"/>',1,0),(1,'badge','<badge value=\"5\"/>',2,0),
                (1,'toast','<toast/>',3,0),(2,'badge','<badge value=\"9\"/>',1,0),(3,'badge','<badge value=\"9\"/>',1,5),
                (4,'badge','<badge value=\"0\"/>',1,0);");
        let mut reader = BadgeDatabase::open_path(path.to_str().unwrap()).unwrap();
        let mail = |number| TaskbarApplicationBadge {
            application_id: "Mail!App".into(),
            value: TaskbarBadgeValue::Number(number),
        };
        assert_eq!(reader.poll(), Ok(Some(vec![mail(5)])));
        assert_eq!(reader.poll(), Ok(None));
        run(c"UPDATE Notification SET Payload='<badge value=\"6\"/>' WHERE HandlerId=1");
        assert_eq!(reader.poll(), Ok(Some(vec![mail(6)])));
        run(c"DELETE FROM Notification WHERE HandlerId=1");
        assert_eq!(reader.poll(), Ok(Some(Vec::new())));
        drop(reader);
        drop(writer);
        std::fs::remove_file(path).unwrap();
    }
}
