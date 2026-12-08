//! Logging with `tracing`. The text is not Node's (nothing greps it); the contract is that per-call lines carry a
//! `call_sid` field through a span, and that errors never carry secrets or LLM bodies above debug level.
use std::io::IsTerminal;
use tracing::Span;
use tracing_subscriber::EnvFilter;

/// Install the global subscriber (idempotent): one line per event on stdout, `RUST_LOG` honoured, `info` by default.
pub fn init() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stdout)
        .with_ansi(std::io::stdout().is_terminal())
        .with_target(true)
        .try_init();
}

/// The span every per-call task runs in, so each line it logs carries `call_sid`.
pub fn call_span(call_sid: &str) -> Span {
    tracing::info_span!("call", call_sid = %call_sid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::sync::{Arc, Mutex};
    use tracing::Instrument;
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Buf;
        fn make_writer(&'a self) -> Buf {
            self.clone()
        }
    }

    #[tokio::test]
    async fn a_line_logged_inside_a_call_span_carries_the_call_sid() {
        let buf = Buf::default();
        let subscriber = tracing_subscriber::fmt().with_writer(buf.clone()).with_ansi(false).finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        async { tracing::info!(target: "Session", "Silence breach 1") }.instrument(call_span("CA0001")).await;
        tracing::info!(target: "Server", "outside any call");
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].contains("call_sid=CA0001") && lines[0].contains("Silence breach 1"), "{}", lines[0]);
        assert!(!lines[1].contains("call_sid"), "{}", lines[1]);
    }
}
