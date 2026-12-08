//! Parse Conversation Relay frames and build replies. Runs offline.
//!
//! `cargo run --example relay_frames`

use conversation_relay_kit::relay::{
    EndFrame, IncomingFrame, OutgoingFrame, SendDigitsFrame, TextFrame,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let wire = [
        r#"{"type":"setup","sessionId":"VX00000000000000000000000000000000","callSid":"CA00000000000000000000000000000000","from":"+15550100001","to":"+15550100002","customParameters":{"plan":"gold"}}"#,
        r#"{"type":"prompt","voicePrompt":"What are your opening hours?","lang":"en-US","last":true}"#,
        r#"{"type":"interrupt","utteranceUntilInterrupt":"We are open","durationUntilInterruptMs":460}"#,
        r#"{"type":"somethingNew","x":1}"#,
    ];
    for text in wire {
        match IncomingFrame::parse(text)? {
            IncomingFrame::Setup(s) => println!("setup for call {:?}", s.call_sid),
            IncomingFrame::Prompt(p) => {
                println!("caller said: {}", p.voice_prompt);
                // Stream the answer as tokens; `last` closes the turn.
                let reply = [
                    OutgoingFrame::from(TextFrame::new("We open at nine ")),
                    OutgoingFrame::from(TextFrame::new("and close at five.").last(true)),
                ];
                for frame in reply {
                    println!("-> {}", frame.to_json());
                }
            }
            IncomingFrame::Unknown(u) => println!("unknown frame type {:?} kept as is", u.type_),
            other => println!("other frame: {other:?}"),
        }
    }

    // Constructors validate what Twilio would reject.
    println!(
        "-> {}",
        OutgoingFrame::from(SendDigitsFrame::new("9www4085551212")?).to_json()
    );
    println!(
        "send_digits(\"abc\") is an error: {}",
        SendDigitsFrame::new("abc").is_err()
    );
    println!(
        "-> {}",
        OutgoingFrame::from(EndFrame::with_handoff(
            &serde_json::json!({"reason": "transfer"})
        )?)
        .to_json()
    );
    Ok(())
}
