//! Reading lines inside `tokio::select!`.

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

/// Reads newline-terminated lines. [`LineReader::next_line`] can be dropped at
/// any point and called again: the part already read is kept. With tokio's own
/// `read_line`/`read_until` a caller that loses a `select!` mid-line, or clears
/// its buffer before the next call, loses the first half of the line.
pub struct LineReader<R> {
    reader: BufReader<R>,
    partial: Vec<u8>,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            partial: Vec::new(),
        }
    }

    /// The next line with its newline, or `None` at the end of the input. A
    /// last line that has no newline is returned as it is.
    pub async fn next_line(&mut self) -> std::io::Result<Option<Vec<u8>>> {
        self.reader.read_until(b'\n', &mut self.partial).await?;
        let line = std::mem::take(&mut self.partial);
        Ok((!line.is_empty()).then_some(line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn a_line_survives_being_interrupted_halfway() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut lines = LineReader::new(rx);
        tx.write_all(b"{\"type\":").await.unwrap();
        let interrupted = tokio::time::timeout(Duration::from_millis(20), lines.next_line()).await;
        assert!(interrupted.is_err());
        tx.write_all(b"\"text\"}\nlast").await.unwrap();
        drop(tx);
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some(&b"{\"type\":\"text\"}\n"[..])
        );
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(&b"last"[..]));
        assert_eq!(lines.next_line().await.unwrap(), None);
    }
}
