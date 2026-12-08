//! serverConfig.json variants. Each is the shipped file with a few edits, so key order is the shipped order
//! unless a variant says otherwise (attribute order in the TwiML follows the config's key order).
use serde_json::{Value, json};
use std::path::Path;

fn shipped() -> Value {
    let p = crate::support::crate_root().join("assets").join("serverConfig.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn cfg(v: &mut Value) -> &mut serde_json::Map<String, Value> {
    v["ConversationRelay"]["Configuration"].as_object_mut().unwrap()
}

#[rustfmt::skip]
pub fn write_all(fx: &Path) -> anyhow::Result<()> {
    let dir = fx.join("configs");
    std::fs::create_dir_all(&dir)?;
    let mut out: Vec<(&str, Value)> = vec![];
    let mut variant = |name: &'static str, f: &dyn Fn(&mut Value)| {
        let mut v = shipped();
        f(&mut v);
        out.push((name, v));
    };
    let silence = |v: &mut Value, threshold: f64, messages: Value| {
        v["ConversationRelay"]["SilenceDetection"] = json!({"enabled": true, "secondsThreshold": threshold, "messages": messages});
    };
    variant("silence_fast", &|v| silence(v, 0.4, json!(["Still there?", "Just checking you are still there?"])));
    variant("silence_one_message", &|v| silence(v, 0.4, json!(["Still there?"])));
    variant("silence_no_messages", &|v| silence(v, 0.4, json!([])));
    variant("silence_disabled", &|v| v["ConversationRelay"]["SilenceDetection"]["enabled"] = json!(false));
    variant("silence_absent", &|v| {
        v["ConversationRelay"].as_object_mut().unwrap().remove("SilenceDetection");
    });
    variant("listen_mode_on", &|v| v["Server"]["ListenMode"]["enabled"] = json!(true));
    variant("listen_mode_silence", &|v| {
        v["Server"]["ListenMode"]["enabled"] = json!(true);
        silence(v, 0.4, json!(["Still there?"]));
    });
    variant("listen_mode_absent", &|v| {
        v["Server"] = json!({});
    });
    variant("lang_fallback", &|v| {
        let c = cfg(v);
        c.insert("ttsLanguage".into(), json!("en-AU"));
    });
    // --- assets / startup ---
    variant("initial_context_missing", &|v| v["AssetLoader"]["initialContext"] = json!("nope"));
    variant("initial_context_other", &|v| v["AssetLoader"]["initialContext"] = json!("salesContext"));
    variant("initial_context_blank", &|v| v["AssetLoader"]["initialContext"] = json!("   "));
    variant("initial_context_bad_key", &|v| v["AssetLoader"]["initialContext"] = json!("../etc/passwd"));
    variant("loader_unsupported", &|v| v["AssetLoader"]["assetLoaderType"] = json!("sync"));
    // --- TwiML ---
    variant("tw_all_types", &|v| {
        let c = cfg(v);
        c.insert("stringAttr".into(), json!("text"));
        c.insert("boolTrue".into(), json!(true));
        c.insert("boolFalse".into(), json!(false));
        c.insert("intAttr".into(), json!(3));
        c.insert("zeroAttr".into(), json!(0));
        c.insert("floatAttr".into(), json!(1.5));
        c.insert("floatWhole".into(), json!(1.0));
        c.insert("negativeAttr".into(), json!(-2));
        c.insert("bigAttr".into(), json!(12345678901234i64));
        c.insert("emptyAttr".into(), json!(""));
        c.insert("nullAttr".into(), Value::Null);
        c.insert("emptyArrayAttr".into(), json!([]));
        c.insert("arrayAttr".into(), json!(["a", "b"]));
    });
    variant("tw_hints", &|v| cfg(v)["hints"] = json!("Twilio, ConversationRelay, WebSocket"));
    variant("tw_intelligence", &|v| cfg(v)["intelligenceService"] = json!("GAxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"));
    variant("tw_no_languages", &|v| {
        cfg(v).remove("languages");
    });
    variant("tw_empty_languages", &|v| cfg(v)["languages"] = json!([]));
    variant("tw_language_partial", &|v| {
        cfg(v)["languages"] = json!([
            {"code": "en-AU"},
            {"code": "fr-FR", "voice": "VoiceOnly"},
            {"code": "de-DE", "ttsProvider": "Google", "extraAttr": "ignored", "speechModel": ""},
            {"ttsProvider": "NoCode", "voice": "x"}
        ]);
    });
    variant("tw_params_cfg", &|v| {
        cfg(v)["parameters"] = json!([{"name": "callReference", "value": "cfg-ref"}, {"name": "contextKey", "value": "defaultContext"}, {"name": "tier", "value": "gold"}]);
    });
    variant("tw_params_invalid", &|v| {
        cfg(v)["parameters"] = json!([{"name": "", "value": "no-name"}, {"value": "no-name-key"}, {"name": "emptyValue", "value": ""}, {"name": "nullValue", "value": null}, {"name": "numberValue", "value": 42}, {"name": "boolValue", "value": false}, null, "text", {"name": "ok", "value": "kept"}]);
    });
    variant("tw_escaping", &|v| {
        cfg(v)["welcomeGreeting"] = json!("Fish & chips <b>\"quoted\"</b> it's 5 > 3\ttab\nnewline\rreturn");
        cfg(v)["hints"] = json!("a&b,<c>,\"d\",'e'");
    });
    variant("tw_unicode", &|v| {
        cfg(v)["welcomeGreeting"] = json!("Bonjour, ça va? こんにちは 🎉 \u{2028} end");
    });
    for (name, val) in [("tw_interrupt_true", json!(true)), ("tw_interrupt_false", json!(false)), ("tw_interrupt_speech", json!("speech")), ("tw_interrupt_dtmf", json!("dtmf")), ("tw_interrupt_none", json!("none"))] {
        variant(name, &move |v| {
            cfg(v)["interruptible"] = val.clone();
            cfg(v)["welcomeGreetingInterruptible"] = val.clone();
        });
    }
    variant("tw_unknown_attr", &|v| {
        cfg(v).insert("notARealAttribute".into(), json!("passthrough"));
        cfg(v).insert("enableSomething".into(), json!(true));
    });
    variant("tw_attr_order", &|v| {
        let c = cfg(v);
        let mut reordered = serde_json::Map::new();
        for k in ["voice", "ttsProvider", "welcomeGreeting", "dtmfDetection", "ttsLanguage", "languages", "parameters"] {
            if let Some(x) = c.remove(k) {
                reordered.insert(k.into(), x);
            }
        }
        for (k, x) in std::mem::take(c) {
            reordered.insert(k, x);
        }
        *c = reordered;
    });
    variant("tw_no_ttslanguage", &|v| {
        cfg(v).remove("ttsLanguage");
    });
    variant("tw_ttslanguage_en", &|v| cfg(v)["ttsLanguage"] = json!("en-US"));
    variant("tw_empty_configuration", &|v| v["ConversationRelay"]["Configuration"] = json!({}));
    variant("tw_no_configuration", &|v| {
        v["ConversationRelay"].as_object_mut().unwrap().remove("Configuration");
    });
    variant("tw_languages_only_codes", &|v| {
        cfg(v)["languages"] = json!([{"code": "en-AU"}, {"code": "en-NZ"}]);
        cfg(v).remove("ttsLanguage");
    });
    variant("tw_duplicate_language_codes", &|v| {
        cfg(v)["languages"] = json!([{"code": "en-AU", "voice": "first"}, {"code": "en-AU", "voice": "second"}]);
    });
    for (name, v) in out {
        std::fs::write(dir.join(format!("{name}.json")), serde_json::to_string_pretty(&v)? + "\n")?;
    }
    Ok(())
}
