"use strict";
// TwiML goldens: build trees with the real twilio 6.4.0 VoiceResponse (xmlbuilder 13.0.2 underneath).
const twilio = require("twilio");
const { GENERATOR, writeFixture } = require("./common.cjs");

// A number whose exact JSON text matters to the Rust parser (1.0, -0, 1e21). JS sees Number(text).
class Raw {
  constructor(text) {
    this.text = text;
  }
}
const R = (t) => new Raw(t);
const node = (name, attrs = [], children = [], text) => {
  const n = { name, attrs, children };
  if (text !== undefined) n.text = text;
  return n;
};
const A = (name, value) => [name, value];

const SERVER_CONFIG = {
  welcomeGreeting: "Hello there! How can I assist you with Conversation Relay today?",
  welcomeGreetingInterruptible: "any",
  transcriptionLanguage: "multi",
  hints: "",
  interruptible: "any",
  interruptSensitivity: "medium",
  dtmfDetection: true,
  partialPrompts: false,
  profanityFilter: false,
  reportInputDuringAgentSpeech: false,
  preemptible: false,
  debug: "",
  elevenlabsTextNormalization: "",
  intelligenceService: "",
  transcriptionProvider: "Deepgram",
  ttsLanguage: "multi",
  ttsProvider: "ElevenLabs",
  voice: "IKne3meq5aSn9XLyUdCD",
  speechModel: "nova-3-general",
  languages: [
    { code: "en-AU", ttsProvider: "ElevenLabs", voice: "IKne3meq5aSn9XLyUdCD", transcriptionProvider: "Deepgram", speechModel: "nova-3-general" },
    { code: "en-NZ", ttsProvider: "ElevenLabs", voice: "VEWZvLXUrFL3O7dUnBSW", transcriptionProvider: "Deepgram", speechModel: "nova-3-general" },
    { code: "fr-FR", ttsProvider: "ElevenLabs", voice: "IKne3meq5aSn9XLyUdCD", transcriptionProvider: "Deepgram", speechModel: "nova-3-general" },
    { code: "es-ES", ttsProvider: "ElevenLabs", voice: "IKne3meq5aSn9XLyUdCD", transcriptionProvider: "Deepgram", speechModel: "nova-3-general" },
  ],
  parameters: [{ name: "callReference", value: "" }],
};
const languagesMap = (cfg) => Object.fromEntries((cfg.languages || []).map((l) => [l.code, l]));

const TREE_CASES = [
  { name: "empty_response", description: "Empty response self-closes", tree: node("Response") },
  {
    name: "play_loop",
    description: "Play with loop attribute and a URL text node",
    tree: node("Response", [], [node("Play", [A("loop", 3)], [], "https://demo.twilio.com/docs/classic.mp3")]),
  },
  {
    name: "connect_relay_full",
    description: "Connect action with ConversationRelay, Language and Parameters (plan 6.2 measured example)",
    tree: node("Response", [], [
      node("Connect", [A("action", "https://h/handoff?a=1&b=<2>")], [
        node("ConversationRelay", [
          A("url", "wss://h/x"),
          A("interruptible", true),
          A("dtmfDetection", false),
          A("hints", ["a", "b"]),
          A("welcomeGreeting", 'Hi "there" & <you> é \n x\ttab'),
          A("empty", ""),
        ], [
          node("Language", [A("code", "en-US"), A("ttsProvider", "Google")]),
          node("Parameter", [A("name", "n"), A("value", "it's 'q' > <")]),
          node("Parameter", [A("name", "e"), A("value", "")]),
        ]),
      ]),
    ]),
  },
  {
    name: "play_text_escapes",
    description: "Text node escapes only & < > CR; quotes, LF, TAB literal",
    tree: node("Response", [], [node("Play", [], [], "a<b>c&d\"e\r\n\t'f")]),
  },
  {
    name: "connect_self_closing",
    description: "Element without children or text self-closes",
    tree: node("Response", [], [node("Connect", [A("action", "u")])]),
  },
  {
    name: "parameter_value_unset",
    description: "null attribute value is omitted, not emitted empty",
    tree: node("Response", [], [node("Connect", [], [node("ConversationRelay", [A("url", "wss://h/x")], [node("Parameter", [A("name", "a"), A("value", null)])])])]),
  },
  {
    name: "play_empty_text",
    description: "Empty text yields no text node",
    tree: node("Response", [], [node("Play", [], [], "")]),
  },
  {
    name: "number_rendering",
    description: "JS Number#toString for attribute values (1.0 prints 1, exponents, -0)",
    tree: node("Response", [], [node("N", [
      A("int", 1), A("float_one", R("1.0")), A("half", R("1.5")), A("neg_zero", R("-0")), A("zero", 0),
      A("e21", R("1e21")), A("e20", R("123456789012345680000")), A("e_minus7", R("1e-7")), A("e_minus6", R("0.000001")),
      A("tenth", R("0.1")), A("third", R("0.3333333333333333")), A("hundred", 100), A("neg", R("-1.5")),
      A("big", R("1e300")), A("tiny", R("5e-324")), A("max", R("1.7976931348623157e308")),
      A("e_plus", R("1.5e25")), A("neg_exp", R("-2.5e-10")), A("long_int", R("9007199254740993")),
      A("sum", R("0.30000000000000004")), A("two_e1", R("2e1")), A("exp_form_int", R("1E3")),
    ])]),
  },
  {
    name: "array_rendering",
    description: "Array attribute values join with a space; nested arrays use toString (comma); null entries are empty",
    tree: node("Response", [], [node("N", [
      A("flat", ["a", "b"]), A("nested", ["a", ["b", "c"]]), A("null_inside", [1, null, "z"]), A("empty", []),
      A("bools", [true, false]), A("floats", [R("1.0"), R("2.5")]), A("empty_nested", [[]]), A("empty_then_a", [[], "a"]),
      A("single_nested", [["a"]]), A("deep", ["x", ["y", ["z", 1]]]), A("one", ["only"]), A("strs", ["a b", "c"]),
    ])]),
  },
  {
    name: "attr_duplicates_last_wins",
    description: "Setting an attribute twice keeps the first position and the last value",
    tree: node("Response", [], [node("N", [A("a", 1), A("b", 2), A("a", 3), A("c", null), A("b", "x")])]),
  },
  {
    name: "attr_escapes",
    description: "Attribute escape set is & < \" TAB LF CR only; > ' and other control chars are raw",
    tree: node("Response", [], [node("N", [
      A("amp", "a&b"), A("lt", "a<b"), A("gt", "a>b"), A("quot", 'a"b'), A("apos", "a'b"), A("tab", "a\tb"),
      A("lf", "a\nb"), A("cr", "a\rb"), A("crlf", "a\r\nb"), A("literal_entity", "&amp;&lt;"),
      A("ctrl", "a\u0001b"), A("del", "a\u007fb"), A("nbsp", "a b"), A("emoji", "😀"),
      A("cjk", "日本語"), A("lsep", "a b"), A("bom", "﻿x"),
    ])]),
  },
  {
    name: "attr_scalars",
    description: "Booleans, empty string, strings that look like numbers",
    tree: node("Response", [], [node("N", [A("t", true), A("f", false), A("empty", ""), A("num_str", "1.0"), A("sp", " "), A("zero_str", "0")])]),
  },
  {
    name: "name_case_and_chars",
    description: "Names are emitted as written; colon, dot, hyphen, underscore and non-ASCII name chars are legal",
    tree: node("Response", [], [node("camelCase", [A("xml:lang", "en"), A("a.b", 1), A("a-b", 2), A("a_b", 3), A("été", 4), A("UPPER", 5)])]),
  },
  {
    name: "generic_say",
    description: "Escape-hatch element with text and attributes",
    tree: node("Response", [], [node("Say", [A("voice", "alice"), A("language", "en-GB")], [], "Hello & welcome > <all>")]),
  },
  {
    name: "child_order_interleaved",
    description: "Children appear in call order; Language and Parameter interleave",
    tree: node("Response", [], [node("Connect", [], [node("ConversationRelay", [A("url", "wss://h/x")], [
      node("Language", [A("code", "a")]), node("Parameter", [A("name", "p1"), A("value", "v1")]),
      node("Language", [A("code", "b")]), node("Parameter", [A("name", "p2"), A("value", "v2")]),
    ])])]),
  },
  {
    name: "multiple_top_level",
    description: "Several siblings under Response",
    tree: node("Response", [], [node("Play", [], [], "https://a/x.mp3"), node("Connect", [A("action", "u")]), node("Play", [A("loop", 0)], [], "https://b/y.mp3")]),
  },
  {
    name: "text_unicode_and_space",
    description: "Non-ASCII, emoji and edge whitespace in text nodes are literal",
    tree: node("Response", [], [node("Say", [], [], "  é 😀 日本\n\ttrailing  ")]),
  },
  {
    name: "text_before_children",
    description: "An element with both text and children: text is written first (the generator adds text before children)",
    tree: node("Response", [], [node("Say", [A("a", 1)], [node("Break", [A("time", "1s")])], "before")]),
  },
  {
    name: "deviation_object_attr",
    description: "DEVIATION: node prints [object Object] for an object attribute value; the crate must return Err instead",
    deviation: "object attribute values are rejected by the crate",
    tree: node("Response", [], [node("N", [A("o", { k: "v" })])]),
  },
  {
    name: "error_attr_name_space",
    description: "Invalid attribute name throws in node",
    expected_error: "Invalid character in name",
    tree: node("Response", [], [node("N", [A("bad name", "x")])]),
  },
  {
    name: "error_attr_name_leading_digit",
    description: "Attribute name starting with a digit throws in node",
    expected_error: "Invalid character in name",
    tree: node("Response", [], [node("N", [A("1a", "x")])]),
  },
  {
    name: "error_element_name",
    description: "Invalid element name throws in node",
    expected_error: "Invalid character in name",
    tree: node("Response", [], [node("bad name", [])]),
  },
  {
    name: "error_text_control_char",
    description: "Text with a character outside the XML 1.0 Char production throws in node",
    expected_error: "Invalid character in string",
    tree: node("Response", [], [node("Play", [], [], "a\u0001b")]),
  },
];

// ---- builders -------------------------------------------------------------------------------

const toJs = (v) => {
  if (v instanceof Raw) return Number(v.text);
  if (Array.isArray(v)) return v.map(toJs);
  return v;
};
const attrObject = (pairs) => {
  const o = {};
  for (const [k, v] of pairs) o[k] = toJs(v); // JS object: duplicate key keeps first position
  return o;
};
function build(parent, n) {
  for (const c of n.children) {
    const el = parent.addChild(c.name, attrObject(c.attrs));
    if (c.text !== undefined) el.addText(c.text);
    build(el, c);
  }
}
function buildTree(tree) {
  const response = new twilio.twiml.VoiceResponse();
  if (tree.text !== undefined) response.addText(tree.text);
  build(response, tree);
  return response.toString();
}

// The server's TwilioService.connectConversationRelay, with the real typed builder.
function serverRecipe(c) {
  const filterUnsetValues = (config) => {
    const out = {};
    Object.entries(config).forEach(([k, v]) => {
      if (v !== null && v !== undefined && v !== "" && !(Array.isArray(v) && v.length === 0)) out[k] = v;
    });
    return out;
  };
  const response = new twilio.twiml.VoiceResponse();
  const connect = response.connect({ action: `https://${c.server_base_url}/handoff` });
  const filtered = filterUnsetValues(c.config);
  const { languages: _l, parameters: configParameters, ...attributes } = filtered;
  const relay = connect.conversationRelay({ url: `wss://${c.server_base_url}/conversation-relay`, ...attributes });
  const languages = c.languages;
  const LANGUAGE_ATTRS = ["ttsProvider", "voice", "transcriptionProvider", "speechModel"];
  if (languages) {
    Object.keys(languages).forEach((code) => {
      const lc = languages[code];
      if (!lc) return;
      const a = { code };
      LANGUAGE_ATTRS.forEach((k) => {
        if (lc[k]) a[k] = lc[k];
      });
      relay.language(a);
    });
  }
  if (languages && Object.keys(languages).length > 0) relay.parameter({ name: "crLanguages", value: Object.keys(languages).join(",") });
  if (attributes.ttsLanguage) relay.parameter({ name: "crTtsLanguage", value: attributes.ttsLanguage });
  const merged = {};
  if (Array.isArray(configParameters)) {
    configParameters.forEach((e) => {
      if (e && typeof e.name === "string" && e.name !== "" && e.value !== undefined && e.value !== null && e.value !== "") merged[e.name] = String(e.value);
    });
  }
  Object.assign(merged, c.call_parameters);
  Object.entries(merged).forEach(([name, value]) => relay.parameter({ name, value }));
  return response.toString();
}

const SERVER_CASES = [
  {
    name: "server_full_config",
    description: "The server's real conversationRelay block (serverConfig.json) with no per-call parameters",
    server_base_url: "example.ngrok.test",
    config: SERVER_CONFIG,
    languages: languagesMap(SERVER_CONFIG),
    call_parameters: {},
  },
  {
    name: "server_per_call_parameters",
    description: "Per-call parameters override config values of the same name and each name is emitted once",
    server_base_url: "example.ngrok.test",
    config: { ...SERVER_CONFIG, parameters: [{ name: "callReference", value: "cfg" }, { name: "keep", value: 7 }, { name: "", value: "x" }, { name: "nov" }] },
    languages: languagesMap(SERVER_CONFIG),
    call_parameters: { callReference: "ref-123", extra: "a&b \"c\"" },
  },
  {
    name: "server_minimal_config",
    description: "Only a greeting: no languages, no ttsLanguage, so no synthetic Parameters",
    server_base_url: "example.ngrok.test",
    config: { welcomeGreeting: "Hi" },
    languages: {},
    call_parameters: {},
  },
  {
    name: "server_partial_language_attrs",
    description: "Language entries emit only the attributes that are set",
    server_base_url: "h.test",
    config: { ttsProvider: "Google", dtmfDetection: false, hints: "a,b", interruptible: false },
    languages: { "en-US": { voice: "Journey" }, "de-DE": { ttsProvider: "ElevenLabs", speechModel: "x", transcriptionProvider: "" } },
    call_parameters: {},
  },
];

function rawJson(obj) {
  // JSON.stringify with Raw numbers written as their exact source text.
  const text = JSON.stringify(obj, (_k, v) => (v instanceof Raw ? `@@RAW:${v.text}@@` : v));
  return text.replace(/"@@RAW:(.*?)@@"/g, "$1");
}

function run() {
  for (const c of TREE_CASES) {
    const meta = { name: c.name, description: c.description, generator: GENERATOR, kind: "tree", tree: c.tree, expected_xml_file: `${c.name}.xml` };
    if (c.deviation) meta.deviation = c.deviation;
    if (c.expected_error) {
      let message = null;
      try {
        buildTree(JSON.parse(rawJson(c.tree), (k, v) => v)); // reparse so we build from exactly what is written
      } catch (e) {
        message = e.message;
      }
      if (message === null) throw new Error(`${c.name}: node did not throw`);
      if (!message.includes(c.expected_error)) throw new Error(`${c.name}: unexpected node error: ${message}`);
      meta.expected_error = c.expected_error;
      meta.node_error_message = message;
      delete meta.expected_xml_file;
    } else {
      writeFixture(`twiml/${c.name}.xml`, buildTreeFromRaw(c.tree));
    }
    writeFixture(`twiml/${c.name}.json`, rawJson(meta) + "\n");
  }
  for (const c of SERVER_CASES) {
    const xml = serverRecipe(c);
    const meta = { name: c.name, description: c.description, generator: GENERATOR, kind: "server_recipe", server_base_url: c.server_base_url, config: c.config, languages: c.languages, call_parameters: c.call_parameters, expected_xml_file: `${c.name}.xml` };
    writeFixture(`twiml/${c.name}.xml`, xml);
    writeFixture(`twiml/${c.name}.json`, JSON.stringify(meta, null, 2) + "\n");
  }
  console.log(`twiml: ${TREE_CASES.length} tree cases, ${SERVER_CASES.length} server recipe cases`);
}

// Build from the Raw-aware tree directly (Raw -> Number), identical to what the Rust side parses.
function buildTreeFromRaw(tree) {
  return buildTree(tree);
}

module.exports = { run };
