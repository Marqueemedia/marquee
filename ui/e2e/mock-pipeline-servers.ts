/**
 * Local mock servers for full-stack Acquisition Pipeline E2E tests:
 * - Mock Torznab Indexer (`t=caps`, `t=movie`, `t=search`)
 * - Mock qBittorrent WebUI v2 (`/api/v2/auth/login`, `/app/version`, `/torrents/add`, `/torrents/info`, `/torrents/files`, `/torrents/trackers`, `/torrents/setCategory`, `/torrents/delete`)
 * - Mock Webhook Notification Receiver verifying `X-Marquee-Event` and HMAC-SHA256 `X-Marquee-Signature-256`
 */
import crypto from 'node:crypto';
import http from 'node:http';

function listenEphemeral(server: http.Server): Promise<number> {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const addr = server.address();
      if (!addr || typeof addr === 'string') {
        reject(new Error('Failed to bind ephemeral TCP port'));
        return;
      }
      resolve(addr.port);
    });
  });
}

function closeServer(server: http.Server): Promise<void> {
  return new Promise((resolve) => server.close(() => resolve()));
}

async function readBodyBuffer(req: http.IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  return Buffer.concat(chunks);
}

export interface MockTorznabRelease {
  title: string;
  infoHash: string;
  sizeBytes: number;
  seeders: number;
  peers: number;
  category?: number;
}

export interface MockTorznabHandle {
  baseUrl: string;
  apiKey: string;
  stats: { capsCalls: number; searchCalls: number };
  close: () => Promise<void>;
}

export async function startMockTorznabIndexer(
  releases: MockTorznabRelease[],
  apiKey = 'e2e-torznab-key',
): Promise<MockTorznabHandle> {
  const stats = { capsCalls: 0, searchCalls: 0 };

  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const t = url.searchParams.get('t') ?? '';

    if (t === 'caps') {
      stats.capsCalls += 1;
      res.writeHead(200, { 'Content-Type': 'application/xml; charset=utf-8' });
      res.end(`<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server version="1.0" title="Marquee E2E Torznab"/>
  <limits max="100" default="50"/>
  <searching>
    <search available="yes" supportedParams="q"/>
    <movie-search available="yes" supportedParams="q,imdbid,tmdbid"/>
    <tv-search available="yes" supportedParams="q,tvdbid,season,ep"/>
  </searching>
  <categories>
    <category id="2000" name="Movies">
      <subcat id="2040" name="Movies/HD"/>
      <subcat id="2045" name="Movies/UHD"/>
    </category>
  </categories>
</caps>`);
      return;
    }

    if (t === 'movie' || t === 'search' || t === 'tvsearch') {
      stats.searchCalls += 1;
      const itemsXml = releases
        .map((rel) => {
          const magnet = `magnet:?xt=urn:btih:${rel.infoHash}&amp;dn=${encodeURIComponent(rel.title)}`;
          const cat = rel.category ?? 2040;
          return `
    <item>
      <title>${rel.title}</title>
      <guid isPermaLink="false">e2e-${rel.infoHash}</guid>
      <pubDate>Tue, 30 Dec 2026 12:00:00 +0000</pubDate>
      <size>${rel.sizeBytes}</size>
      <link>${magnet}</link>
      <enclosure url="${magnet}" length="${rel.sizeBytes}" type="application/x-bittorrent"/>
      <torznab:attr name="category" value="${cat}"/>
      <torznab:attr name="seeders" value="${rel.seeders}"/>
      <torznab:attr name="peers" value="${rel.peers}"/>
      <torznab:attr name="infohash" value="${rel.infoHash}"/>
      <torznab:attr name="downloadvolumefactor" value="0"/>
      <torznab:attr name="uploadvolumefactor" value="1"/>
    </item>`;
        })
        .join('\n');

      res.writeHead(200, { 'Content-Type': 'application/rss+xml; charset=utf-8' });
      res.end(`<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <title>Marquee E2E Torznab</title>
    ${itemsXml}
  </channel>
</rss>`);
      return;
    }

    res.writeHead(404);
    res.end('Not found');
  });

  const port = await listenEphemeral(server);
  return {
    baseUrl: `http://127.0.0.1:${port}`,
    apiKey,
    stats,
    close: () => closeServer(server),
  };
}

export interface MockQbitTorrent {
  hash: string;
  name: string;
  category: string;
  state: string;
  progress: number;
  size: number;
  content_path: string;
  save_path: string;
  files: Array<{ name: string; size: number }>;
}

export interface MockQbitHandle {
  baseUrl: string;
  torrents: MockQbitTorrent[];
  stats: { loginCalls: number; addCalls: number; infoCalls: number };
  setTorrentState: (hash: string, patch: Partial<MockQbitTorrent>) => void;
  close: () => Promise<void>;
}

export async function startMockQbitServer(opts: {
  username: string;
  password: string;
  savePath: string;
  defaultFileName: string;
  defaultFileSize: number;
}): Promise<MockQbitHandle> {
  const torrents: MockQbitTorrent[] = [];
  const stats = { loginCalls: 0, addCalls: 0, infoCalls: 0 };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const p = url.pathname;

    if (req.method === 'POST' && p === '/api/v2/auth/login') {
      stats.loginCalls += 1;
      const body = (await readBodyBuffer(req)).toString('utf8');
      const params = new URLSearchParams(body);
      if (params.get('username') === opts.username && params.get('password') === opts.password) {
        res.writeHead(200, {
          'Content-Type': 'text/plain',
          'Set-Cookie': 'SID=e2e-qbit-sid; Path=/',
        });
        res.end('Ok.');
      } else {
        res.writeHead(200, { 'Content-Type': 'text/plain' });
        res.end('Fails.');
      }
      return;
    }

    if (req.method === 'GET' && p === '/api/v2/app/version') {
      res.writeHead(200, { 'Content-Type': 'text/plain' });
      res.end('v5.0.0');
      return;
    }

    if (req.method === 'POST' && p === '/api/v2/torrents/add') {
      stats.addCalls += 1;
      const raw = (await readBodyBuffer(req)).toString('utf8');
      const hashMatch = raw.match(/urn:btih:([0-9a-fA-F]{40})/);
      const dnMatch = raw.match(/[?&]dn=([^&\r\n"]+)/);
      const catMatch = raw.match(/name="category"\r\n\r\n([^\r\n]+)/);
      const hash = (hashMatch?.[1] ?? 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa').toLowerCase();
      const name = dnMatch ? decodeURIComponent(dnMatch[1]) : 'E2E.Grabbed.Release';
      const category = catMatch?.[1]?.trim() || 'movies';

      const existingIdx = torrents.findIndex((t) => t.hash === hash);
      const item: MockQbitTorrent = {
        hash,
        name,
        category,
        state: 'downloading',
        progress: 0.45,
        size: opts.defaultFileSize,
        save_path: opts.savePath,
        content_path: `${opts.savePath}/${opts.defaultFileName}`,
        files: [{ name: opts.defaultFileName, size: opts.defaultFileSize }],
      };
      if (existingIdx >= 0) torrents[existingIdx] = item;
      else torrents.push(item);

      res.writeHead(200, { 'Content-Type': 'text/plain' });
      res.end('Ok.');
      return;
    }

    if (req.method === 'GET' && p === '/api/v2/torrents/info') {
      stats.infoCalls += 1;
      const hashesParam = url.searchParams.get('hashes');
      const list = hashesParam
        ? torrents.filter((t) => hashesParam.toLowerCase().split('|').includes(t.hash))
        : torrents;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify(
          list.map((t) => ({
            hash: t.hash,
            infohash_v1: t.hash,
            infohash_v2: '',
            name: t.name,
            category: t.category,
            tags: '',
            state: t.state,
            size: t.size,
            amount_left: t.progress >= 1 ? 0 : Math.round(t.size * (1 - t.progress)),
            progress: t.progress,
            dlspeed: t.progress >= 1 ? 0 : 12_500_000,
            upspeed: 0,
            eta: t.progress >= 1 ? 0 : 120,
            ratio: 1.0,
            seeding_time: 60,
            num_seeds: 12,
            num_complete: 12,
            content_path: t.content_path,
            save_path: t.save_path,
          })),
        ),
      );
      return;
    }

    if (req.method === 'GET' && p === '/api/v2/torrents/files') {
      const hash = (url.searchParams.get('hash') ?? '').toLowerCase();
      const t = torrents.find((x) => x.hash === hash);
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(t?.files ?? []));
      return;
    }

    if (req.method === 'GET' && p === '/api/v2/torrents/trackers') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify([{ url: 'https://tracker.e2e.local/announce', status: 2, msg: '' }]));
      return;
    }

    if (
      req.method === 'POST' &&
      (p === '/api/v2/torrents/setCategory' ||
        p === '/api/v2/torrents/createCategory' ||
        p === '/api/v2/torrents/delete' ||
        p === '/api/v2/torrents/setForceStart')
    ) {
      res.writeHead(200, { 'Content-Type': 'text/plain' });
      res.end('Ok.');
      return;
    }

    res.writeHead(404);
    res.end('Not found');
  });

  const port = await listenEphemeral(server);
  return {
    baseUrl: `http://127.0.0.1:${port}`,
    torrents,
    stats,
    setTorrentState: (hash, patch) => {
      const t = torrents.find((x) => x.hash === hash.toLowerCase());
      if (t) Object.assign(t, patch);
    },
    close: () => closeServer(server),
  };
}

export interface ReceivedWebhook {
  event: string;
  signature: string | null;
  signatureValid: boolean;
  payload: Record<string, unknown>;
}

export interface MockWebhookHandle {
  url: string;
  signingSecret: string;
  received: ReceivedWebhook[];
  close: () => Promise<void>;
}

export async function startMockWebhookReceiver(
  signingSecret = 'e2e-webhook-hmac-secret',
): Promise<MockWebhookHandle> {
  const received: ReceivedWebhook[] = [];

  const server = http.createServer(async (req, res) => {
    if (req.method === 'POST') {
      const rawBuf = await readBodyBuffer(req);
      const event = String(req.headers['x-marquee-event'] ?? '');
      const signature = req.headers['x-marquee-signature-256']
        ? String(req.headers['x-marquee-signature-256'])
        : null;
      const expected = `sha256=${crypto.createHmac('sha256', signingSecret).update(rawBuf).digest('hex')}`;
      let payload: Record<string, unknown> = {};
      try {
        payload = JSON.parse(rawBuf.toString('utf8')) as Record<string, unknown>;
      } catch {
        // Keep empty
      }
      received.push({
        event,
        signature,
        signatureValid: signature === expected,
        payload,
      });
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ ok: true }));
      return;
    }
    res.writeHead(404);
    res.end();
  });

  const port = await listenEphemeral(server);
  return {
    url: `http://127.0.0.1:${port}/webhook`,
    signingSecret,
    received,
    close: () => closeServer(server),
  };
}
