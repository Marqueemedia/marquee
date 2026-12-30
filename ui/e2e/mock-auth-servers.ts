/**
 * Self-contained local Node test servers for SSO (OIDC RS256+PKCE), Jellyfin auth,
 * Reverse Proxy (with subpath & Forward-Auth header injection), and isolated `marquee serve`
 * instances serving the embedded production UI bundle.
 *
 * Zero external network calls or Docker dependencies required.
 */
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');

function base64Url(input: Buffer | string): string {
  return Buffer.from(input)
    .toString('base64')
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/g, '');
}

async function readBody(req: http.IncomingMessage): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  return Buffer.concat(chunks).toString('utf8');
}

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
  return new Promise((resolve) => {
    server.close(() => resolve());
  });
}

export interface MockOidcUser {
  sub: string;
  preferred_username: string;
  email: string;
  groups: string[];
}

export interface MockOidcIdpHandle {
  issuerUrl: string;
  clientId: string;
  clientSecret: string;
  setNextUser: (user: MockOidcUser) => void;
  stats: { authorizeCalls: number; tokenCalls: number; userinfoCalls: number };
  close: () => Promise<void>;
}

/**
 * Starts a standards-compliant local OIDC Identity Provider with:
 * - Real RSA-2048 JWKS (`RS256`)
 * - Authorization Code flow with PKCE `S256` verification
 * - Cryptographically signed `id_token` (`iss`, `sub`, `aud`, `exp`, `iat`, `nonce`, `groups`)
 * - Bearer-authenticated `/userinfo` endpoint
 */
function generateSelfSignedCert(): { key: string; cert: string } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-tls-e2e-'));
  const keyPath = path.join(dir, 'key.pem');
  const certPath = path.join(dir, 'cert.pem');
  try {
    execFileSync(
      'openssl',
      [
        'req',
        '-x509',
        '-newkey',
        'rsa:2048',
        '-nodes',
        '-keyout',
        keyPath,
        '-out',
        certPath,
        '-days',
        '1',
        '-subj',
        '/CN=127.0.0.1',
        '-addext',
        'subjectAltName=IP:127.0.0.1,DNS:localhost',
      ],
      { stdio: 'ignore' },
    );
    return {
      key: fs.readFileSync(keyPath, 'utf8'),
      cert: fs.readFileSync(certPath, 'utf8'),
    };
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

export async function startMockOidcIdp(opts?: {
  clientId?: string;
  clientSecret?: string;
  tls?: boolean;
}): Promise<MockOidcIdpHandle> {
  const clientId = opts?.clientId ?? 'marquee-e2e-client';
  const clientSecret = opts?.clientSecret ?? 'marquee-e2e-oidc-secret';
  const kid = 'e2e-rsa-key-1';

  const { privateKey, publicKey } = crypto.generateKeyPairSync('rsa', {
    modulusLength: 2048,
  });
  const exportedPub = publicKey.export({ format: 'jwk' }) as Record<string, unknown>;
  const jwk = {
    ...exportedPub,
    use: 'sig',
    alg: 'RS256',
    kid,
  };

  let nextUser: MockOidcUser = {
    sub: 'oidc-user-1',
    preferred_username: 'oidc_viewer',
    email: 'oidc_viewer@e2e.local',
    groups: ['marquee-viewers'],
  };

  const pendingCodes = new Map<
    string,
    {
      nonce: string;
      codeChallenge: string;
      redirectUri: string;
      user: MockOidcUser;
    }
  >();
  const accessTokens = new Map<string, MockOidcUser>();
  const stats = { authorizeCalls: 0, tokenCalls: 0, userinfoCalls: 0 };

  let issuerUrl = '';

  function signJwt(payload: Record<string, unknown>): string {
    const header = { alg: 'RS256', typ: 'JWT', kid };
    const encodedHeader = base64Url(JSON.stringify(header));
    const encodedPayload = base64Url(JSON.stringify(payload));
    const signingInput = `${encodedHeader}.${encodedPayload}`;
    const signature = crypto.sign('RSA-SHA256', Buffer.from(signingInput), privateKey);
    return `${signingInput}.${base64Url(signature)}`;
  }

  const requestHandler = async (req: http.IncomingMessage, res: http.ServerResponse) => {
    const url = new URL(req.url ?? '/', issuerUrl);

    if (req.method === 'GET' && url.pathname === '/.well-known/openid-configuration') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          issuer: issuerUrl,
          authorization_endpoint: `${issuerUrl}/authorize`,
          token_endpoint: `${issuerUrl}/token`,
          userinfo_endpoint: `${issuerUrl}/userinfo`,
          jwks_uri: `${issuerUrl}/jwks`,
          response_types_supported: ['code'],
          subject_types_supported: ['public'],
          id_token_signing_alg_values_supported: ['RS256'],
          token_endpoint_auth_methods_supported: ['client_secret_basic', 'client_secret_post'],
          code_challenge_methods_supported: ['S256'],
          scopes_supported: ['openid', 'profile', 'email', 'groups'],
        }),
      );
      return;
    }

    if (req.method === 'GET' && url.pathname === '/jwks') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ keys: [jwk] }));
      return;
    }

    if (req.method === 'GET' && url.pathname === '/authorize') {
      stats.authorizeCalls += 1;
      const reqClientId = url.searchParams.get('client_id');
      const redirectUri = url.searchParams.get('redirect_uri') ?? '';
      const state = url.searchParams.get('state') ?? '';
      const nonce = url.searchParams.get('nonce') ?? '';
      const codeChallenge = url.searchParams.get('code_challenge') ?? '';
      const codeChallengeMethod = url.searchParams.get('code_challenge_method') ?? '';

      if (reqClientId !== clientId || !redirectUri || codeChallengeMethod !== 'S256' || !codeChallenge) {
        res.writeHead(400, { 'Content-Type': 'text/plain' });
        res.end('Invalid authorize parameters');
        return;
      }

      const code = `code_${crypto.randomBytes(16).toString('hex')}`;
      pendingCodes.set(code, {
        nonce,
        codeChallenge,
        redirectUri,
        user: { ...nextUser, groups: [...nextUser.groups] },
      });

      const target = new URL(redirectUri);
      target.searchParams.set('code', code);
      target.searchParams.set('state', state);
      res.writeHead(302, { Location: target.toString() });
      res.end();
      return;
    }

    if (req.method === 'POST' && url.pathname === '/token') {
      stats.tokenCalls += 1;
      const raw = await readBody(req);
      const params = new URLSearchParams(raw);

      let presentedId = params.get('client_id') ?? '';
      let presentedSecret = params.get('client_secret') ?? '';
      const authHeader = req.headers.authorization;
      if (authHeader?.startsWith('Basic ')) {
        const decoded = Buffer.from(authHeader.slice(6), 'base64').toString('utf8');
        const colonIdx = decoded.indexOf(':');
        if (colonIdx >= 0) {
          presentedId = decodeURIComponent(decoded.slice(0, colonIdx));
          presentedSecret = decodeURIComponent(decoded.slice(colonIdx + 1));
        }
      }

      if (presentedId !== clientId || presentedSecret !== clientSecret) {
        res.writeHead(401, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'invalid_client' }));
        return;
      }

      const code = params.get('code') ?? '';
      const codeVerifier = params.get('code_verifier') ?? '';
      const redirectUri = params.get('redirect_uri') ?? '';
      const pending = pendingCodes.get(code);
      pendingCodes.delete(code);

      if (!pending || pending.redirectUri !== redirectUri) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'invalid_grant' }));
        return;
      }

      // Verify PKCE S256
      const computedChallenge = base64Url(crypto.createHash('sha256').update(codeVerifier).digest());
      if (computedChallenge !== pending.codeChallenge) {
        res.writeHead(400, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'invalid_grant', error_description: 'PKCE verifier mismatch' }));
        return;
      }

      const now = Math.floor(Date.now() / 1000);
      const idToken = signJwt({
        iss: issuerUrl,
        sub: pending.user.sub,
        aud: clientId,
        iat: now,
        exp: now + 300,
        nonce: pending.nonce,
        preferred_username: pending.user.preferred_username,
        email: pending.user.email,
        email_verified: true,
        groups: pending.user.groups,
      });

      const accessToken = `at_${crypto.randomBytes(16).toString('hex')}`;
      accessTokens.set(accessToken, pending.user);

      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          access_token: accessToken,
          token_type: 'Bearer',
          expires_in: 300,
          id_token: idToken,
        }),
      );
      return;
    }

    if (req.method === 'GET' && url.pathname === '/userinfo') {
      stats.userinfoCalls += 1;
      const auth = req.headers.authorization ?? '';
      const tok = auth.startsWith('Bearer ') ? auth.slice(7).trim() : '';
      const user = accessTokens.get(tok);
      if (!user) {
        res.writeHead(401, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'invalid_token' }));
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          sub: user.sub,
          preferred_username: user.preferred_username,
          email: user.email,
          email_verified: true,
          groups: user.groups,
        }),
      );
      return;
    }

    res.writeHead(404);
    res.end('Not found');
  };

  const server: http.Server = opts?.tls
    ? https.createServer(generateSelfSignedCert(), requestHandler)
    : http.createServer(requestHandler);

  const port = await listenEphemeral(server);
  issuerUrl = `${opts?.tls ? 'https' : 'http'}://127.0.0.1:${port}`;

  return {
    issuerUrl,
    clientId,
    clientSecret,
    setNextUser: (user) => {
      nextUser = user;
    },
    stats,
    close: () => closeServer(server),
  };
}

export interface MockJellyfinHandle {
  serverUrl: string;
  stats: { authSuccesses: number; authFailures: number; logoutCalls: number };
  close: () => Promise<void>;
}

/**
 * Starts a local mock Jellyfin server implementing `/System/Info/Public`,
 * `/Users/AuthenticateByName`, and `/Sessions/Logout`.
 */
export async function startMockJellyfinServer(
  users: Record<string, { id: string; password: string }>,
): Promise<MockJellyfinHandle> {
  const stats = { authSuccesses: 0, authFailures: 0, logoutCalls: 0 };

  const server = http.createServer(async (req, res) => {
    const pathname = new URL(req.url ?? '/', 'http://127.0.0.1').pathname;

    if (req.method === 'GET' && pathname === '/System/Info/Public') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          ServerName: 'Marquee E2E Jellyfin',
          Version: '10.10.0',
          Id: 'jf-e2e-server-1',
        }),
      );
      return;
    }

    if (req.method === 'POST' && pathname === '/Users/AuthenticateByName') {
      const raw = await readBody(req);
      const parsed = JSON.parse(raw || '{}') as { Username?: string; Pw?: string };
      const username = parsed.Username ?? '';
      const pw = parsed.Pw ?? '';
      const rec = users[username];
      if (!rec || rec.password !== pw) {
        stats.authFailures += 1;
        res.writeHead(401, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'Invalid username or password' }));
        return;
      }
      stats.authSuccesses += 1;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          AccessToken: `jf_tok_${crypto.randomBytes(8).toString('hex')}`,
          User: {
            Id: rec.id,
            Name: username,
            Policy: { IsDisabled: false },
          },
        }),
      );
      return;
    }

    if (req.method === 'POST' && pathname === '/Sessions/Logout') {
      stats.logoutCalls += 1;
      res.writeHead(204);
      res.end();
      return;
    }

    res.writeHead(404);
    res.end('Not found');
  });

  const port = await listenEphemeral(server);
  return {
    serverUrl: `http://127.0.0.1:${port}`,
    stats,
    close: () => closeServer(server),
  };
}

export interface ReverseProxyHandle {
  proxyOrigin: string;
  port: number;
  setInjectedHeaders: (headers: Record<string, string>) => void;
  requestedPaths: string[];
  close: () => Promise<void>;
}

/**
 * Starts a local HTTP reverse proxy (mirroring Nginx/Caddy configs in `docker/auth-test/proxy/`)
 * with SSE streaming support, `X-Forwarded-*` headers, and mutable Forward-Auth header injection.
 */
export async function startReverseProxy(opts: {
  upstreamHost?: string;
  upstreamPort: number;
  initialHeaders?: Record<string, string>;
}): Promise<ReverseProxyHandle> {
  const upstreamHost = opts.upstreamHost ?? '127.0.0.1';
  let injectedHeaders: Record<string, string> = { ...(opts.initialHeaders ?? {}) };
  const requestedPaths: string[] = [];

  let proxyPort = 0;

  const server = http.createServer((clientReq, clientRes) => {
    const reqUrl = clientReq.url ?? '/';
    requestedPaths.push(reqUrl);

    const headers: http.OutgoingHttpHeaders = { ...clientReq.headers };
    // Strip any client-supplied Forward-Auth headers before injecting proxy-trusted ones
    for (const key of Object.keys(headers)) {
      if (
        /^remote-(user|email|groups|name)$/i.test(key) ||
        /^x-authentik-/i.test(key) ||
        /^tailscale-user-/i.test(key) ||
        /^cf-access-/i.test(key)
      ) {
        delete headers[key];
      }
    }

    const publicHost = `127.0.0.1:${proxyPort}`;
    headers.host = publicHost;
    headers['x-real-ip'] = '127.0.0.1';
    headers['x-forwarded-for'] = '127.0.0.1';
    headers['x-forwarded-proto'] = 'http';
    headers['x-forwarded-host'] = publicHost;

    for (const [k, v] of Object.entries(injectedHeaders)) {
      headers[k.toLowerCase()] = v;
    }

    const upstreamReq = http.request(
      {
        hostname: upstreamHost,
        port: opts.upstreamPort,
        path: reqUrl,
        method: clientReq.method,
        headers,
      },
      (upstreamRes) => {
        clientRes.writeHead(upstreamRes.statusCode ?? 502, upstreamRes.headers);
        if (typeof clientRes.flushHeaders === 'function') {
          clientRes.flushHeaders();
        }
        upstreamRes.pipe(clientRes);
      },
    );

    upstreamReq.on('error', (err) => {
      if (!clientRes.headersSent) {
        clientRes.writeHead(502, { 'Content-Type': 'text/plain' });
      }
      clientRes.end(`Proxy upstream error: ${err.message}`);
    });

    clientReq.pipe(upstreamReq);
  });

  proxyPort = await listenEphemeral(server);
  return {
    proxyOrigin: `http://127.0.0.1:${proxyPort}`,
    port: proxyPort,
    setInjectedHeaders: (next) => {
      injectedHeaders = { ...next };
    },
    requestedPaths,
    close: () => closeServer(server),
  };
}

export interface IsolatedMarqueeHandle {
  directOrigin: string;
  bindPort: number;
  configDir: string;
  stop: () => Promise<void>;
}

/**
 * Spawns an isolated `target/debug/marquee serve` instance with its own temp SQLite config dir,
 * custom `PUBLIC_URL`, and custom `TRUSTED_PROXIES`.
 */
export async function spawnIsolatedMarquee(opts: {
  publicUrl?: string;
  trustedProxies?: string;
  bindPort: number;
  configDir?: string;
  keepConfigDirOnStop?: boolean;
}): Promise<IsolatedMarqueeHandle> {
  const binary = path.join(REPO_ROOT, 'target/debug/marquee');
  if (!fs.existsSync(binary)) {
    throw new Error(`Missing marquee binary at ${binary}. Build marquee-server first.`);
  }

  const configDir = opts.configDir ?? fs.mkdtempSync(path.join(os.tmpdir(), 'marquee-sso-e2e-'));
  const directOrigin = `http://127.0.0.1:${opts.bindPort}`;
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CONFIG_DIR: configDir,
    MARQUEE_BIND: `127.0.0.1:${opts.bindPort}`,
    RUST_LOG: 'warn,marquee_server=warn',
  };
  if (opts.publicUrl) env.PUBLIC_URL = opts.publicUrl;
  if (opts.trustedProxies !== undefined) env.TRUSTED_PROXIES = opts.trustedProxies;

  const logs: string[] = [];
  const child: ChildProcess = spawn(binary, ['serve'], {
    cwd: REPO_ROOT,
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stdout?.on('data', (c) => logs.push(c.toString()));
  child.stderr?.on('data', (c) => logs.push(c.toString()));

  // Compute healthz path respecting any PUBLIC_URL subpath
  let healthPath = '/healthz';
  if (opts.publicUrl) {
    const sub = new URL(opts.publicUrl).pathname.replace(/\/+$/, '');
    if (sub && sub !== '/') {
      healthPath = `${sub}/healthz`;
    }
  }

  const deadline = Date.now() + 25_000;
  let ready = false;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`marquee exited early (code=${child.exitCode}):\n${logs.join('')}`);
    }
    try {
      const res = await fetch(`${directOrigin}${healthPath}`, {
        signal: AbortSignal.timeout(1_000),
      });
      if (res.ok) {
        ready = true;
        break;
      }
    } catch {
      // Retry until ready
    }
    await new Promise((r) => setTimeout(r, 200));
  }

  if (!ready) {
    child.kill('SIGKILL');
    throw new Error(`Timed out waiting for ${directOrigin}${healthPath}:\n${logs.join('')}`);
  }

  const stop = async () => {
    if (child.exitCode === null) {
      child.kill('SIGTERM');
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          child.kill('SIGKILL');
          resolve();
        }, 4_000);
        child.once('exit', () => {
          clearTimeout(timer);
          resolve();
        });
      });
    }
    if (!opts.keepConfigDirOnStop) {
      fs.rmSync(configDir, { recursive: true, force: true });
    }
  };

  return {
    directOrigin,
    bindPort: opts.bindPort,
    configDir,
    stop,
  };
}
