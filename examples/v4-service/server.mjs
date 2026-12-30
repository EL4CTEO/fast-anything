import { createServer } from 'node:http';
import { openOrders } from './orders.mjs';

const port = Number(process.env.PORT);
if (process.env.HOST !== '127.0.0.1' || !Number.isInteger(port) || port < 1 || port > 65535)
  throw new Error('Run this example with fast service.');

const orders = openOrders();
const account = (id) => Number.isSafeInteger(id) && id > 0;
const server = createServer(async (req, res) => {
  function send(status, data) {
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify(data));
  }

  try {
    const { pathname, searchParams } = new URL(req.url, 'http://127.0.0.1');
    if (req.method === 'GET' && pathname === '/health') return send(200, { ready: true });

    const match = /^\/v1\/customers\/(\d+)\/orders$/.exec(pathname);
    if (req.method === 'GET' && match) {
      const id = Number(match[1]);
      const limit = Number(searchParams.get('limit') ?? 10);
      if (!account(id) || !Number.isInteger(limit) || limit < 1 || limit > 50)
        return send(422, { error: 'invalid account or limit' });
      return send(200, { orders: orders.history(id, limit) });
    }

    if (req.method === 'POST' && pathname === '/v1/summary') {
      if (req.headers['content-type']?.split(';')[0] !== 'application/json')
        return send(415, { error: 'expected JSON' });
      let size = 0;
      const chunks = [];
      for await (const chunk of req) {
        size += chunk.length;
        if (size > 16_384) return send(413, { error: 'request too large' });
        chunks.push(chunk);
      }
      const { customers, fromDay } = JSON.parse(Buffer.concat(chunks).toString('utf8')) ?? {};
      if (
        !Array.isArray(customers) ||
        !customers.length ||
        customers.length > 100 ||
        !customers.every(account) ||
        !Number.isInteger(fromDay) ||
        fromDay < 0 ||
        fromDay >= 365
      )
        return send(422, { error: 'invalid customers or day' });
      return send(200, { totals: orders.summary(customers, fromDay) });
    }
    send(404, { error: 'unknown endpoint' });
  } catch (e) {
    if (e instanceof SyntaxError) return send(400, { error: 'malformed JSON' });
    send(500, { error: 'report unavailable' });
  }
});
server.listen(port, process.env.HOST);
