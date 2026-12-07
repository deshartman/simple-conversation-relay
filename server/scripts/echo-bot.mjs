// Dev-only echo bot for trying RESPONSE_SERVICE_TYPE=http without a real chatbot.
//   node scripts/echo-bot.mjs            (listens on :4000, or $PORT)
// Replies { text: "You said: <text>" }. Text containing "slow" waits 15s
// (to test the timeout and barge-in). Set BOT_KEY to require that
// Authorization header value.
import { createServer } from 'node:http';

createServer((req, res) => {
    let raw = '';
    req.on('data', chunk => (raw += chunk));
    req.on('end', () => {
        if (process.env.BOT_KEY && req.headers.authorization !== process.env.BOT_KEY) {
            res.writeHead(401).end();
            return;
        }
        const { sessionId, text = '' } = JSON.parse(raw || '{}');
        console.log(`[echo-bot] ${sessionId}: ${text}`);
        setTimeout(() => {
            res.writeHead(200, { 'Content-Type': 'application/json' });
            res.end(JSON.stringify({ text: `You said: ${text}` }));
        }, text.includes('slow') ? 15000 : 0);
    });
}).listen(process.env.PORT || 4000, () => console.log('[echo-bot] listening'));
