//! The size of each conversation's first prompt the proxy relays (proxy.rs): a Messages request with one message,
//! for the prompt size chart of the global metrics. Later turns are not recorded.

use super::*;

/// Saves the body size of a conversation's first Messages request (one message): `bytes_in` as the session sent it, `bytes_out` as the proxy sent it on.
pub fn record_prompt_size(conn: &Connection, bytes_in: usize, bytes_out: usize) -> Result<(), String> {
    conn.execute(&format!("INSERT INTO prompt_sizes (at, bytes_in, bytes_out) VALUES ({NOW}, ?1, ?2)"), params![bytes_in as i64, bytes_out as i64])
        .map(|_| ())
        .map_err(err)
}

/// One UTC day's first Messages requests (one message each): how many, and their average body size in bytes before and after trimming.
#[derive(Serialize, Debug, PartialEq)]
pub struct PromptSizeDay {
    pub day: String,
    pub count: i64,
    pub avg_in: f64,
    pub avg_out: f64,
}

/// Every day with a recorded request, oldest first.
pub fn prompt_sizes_per_day(conn: &Connection) -> Result<Vec<PromptSizeDay>, String> {
    let mut stmt = conn.prepare("SELECT date(at), COUNT(*), AVG(bytes_in), AVG(bytes_out) FROM prompt_sizes GROUP BY 1 ORDER BY 1").map_err(err)?;
    let rows = stmt.query_map([], |r| Ok(PromptSizeDay { day: r.get(0)?, count: r.get(1)?, avg_in: r.get(2)?, avg_out: r.get(3)? })).map_err(err)?;
    rows.collect::<Result<_, _>>().map_err(err)
}
