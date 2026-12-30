/**
 * Playwright `globalSetup` / teardown lifecycle manager.
 *
 * Launches an isolated `marquee serve` instance + Vite dev server on dedicated loopback ports,
 * waits for both to become healthy with bounded per-probe timeouts (immune to WSL2 mirrored-network
 * closed-port SYN drops), and returns a teardown hook that terminates both processes cleanly.
 */
import { spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '../..');
const uiRoot = path.resolve(__dirname, '..');
const stateRoot = path.resolve(__dirname, '.state');
const runDir = path.join(stateRoot, 'run');
const configDir = path.join(runDir, 'config');
const mediaRoot = path.join(runDir, 'media');

const API_PORT = Number(process.env.MARQUEE_E2E_API_PORT || 19898);
const UI_PORT = Number(process.env.MARQUEE_E2E_UI_PORT || 15173);

async function waitForHttp(url: string, label: string, timeoutMs: number, proc: ChildProcess): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(`[e2e] ${label} exited prematurely with code ${proc.exitCode}`);
    }
    try {
      const res = await fetch(url, { signal: AbortSignal.timeout(1_000) });
      if (res.ok || res.status < 500) {
        return;
      }
    } catch {
      // Not ready yet; retry shortly.
    }
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error(`[e2e] Timed out waiting for ${label} at ${url} after ${timeoutMs}ms`);
}

function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return Promise.resolve();
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      try {
        proc.kill('SIGKILL');
      } catch {
        // ignore
      }
      resolve();
    }, 5_000);
    proc.once('exit', () => {
      clearTimeout(timer);
      resolve();
    });
    try {
      proc.kill('SIGTERM');
    } catch {
      clearTimeout(timer);
      resolve();
    }
  });
}

export default async function globalSetup(): Promise<() => Promise<void>> {
  const binaryPath =
    process.env.MARQUEE_E2E_BIN || path.join(repoRoot, 'target', 'debug', 'marquee');

  if (!fs.existsSync(binaryPath)) {
    throw new Error(
      `[e2e] Missing marquee binary at ${binaryPath}. Run \`cargo build -p marquee-server\` first.`,
    );
  }

  fs.mkdirSync(stateRoot, { recursive: true });
  fs.rmSync(runDir, { recursive: true, force: true });
  fs.mkdirSync(configDir, { recursive: true });
  for (const sub of ['movies', 'series', 'anime', 'movies-4k', 'downloads']) {
    fs.mkdirSync(path.join(mediaRoot, sub), { recursive: true });
  }

  const apiUrl = `http://127.0.0.1:${API_PORT}`;
  const uiUrl = `http://127.0.0.1:${UI_PORT}`;

  fs.writeFileSync(
    path.join(stateRoot, 'runtime-paths.json'),
    JSON.stringify(
      {
        configDir,
        dbPath: path.join(configDir, 'marquee.sqlite'),
        mediaRoot,
        apiUrl,
        uiUrl,
      },
      null,
      2,
    ),
  );

  const backend = spawn(binaryPath, ['serve'], {
    cwd: repoRoot,
    stdio: ['ignore', 'pipe', 'pipe'],
    env: {
      ...process.env,
      CONFIG_DIR: configDir,
      MARQUEE_BIND: `127.0.0.1:${API_PORT}`,
      PUBLIC_URL: uiUrl,
      RUST_LOG: process.env.MARQUEE_E2E_RUST_LOG || 'warn,marquee_server=warn',
    },
  });

  const backendErr: string[] = [];
  backend.stderr?.on('data', (chunk) => backendErr.push(String(chunk)));

  let frontend: ChildProcess | null = null;

  try {
    await waitForHttp(`${apiUrl}/healthz`, 'marquee-server', 30_000, backend);

    const viteBin = path.join(uiRoot, 'node_modules', '.bin', 'vite');
    frontend = spawn(viteBin, ['--host', '127.0.0.1', '--port', String(UI_PORT), '--strictPort'], {
      cwd: uiRoot,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        ...process.env,
        VITE_PORT: String(UI_PORT),
        VITE_API_TARGET: apiUrl,
      },
    });

    await waitForHttp(uiUrl, 'vite dev server', 30_000, frontend);
  } catch (err) {
    await stopProcess(frontend);
    await stopProcess(backend);
    if (backendErr.length > 0) {
      console.error('[e2e] marquee-server stderr:\n', backendErr.join(''));
    }
    throw err;
  }

  return async () => {
    await stopProcess(frontend);
    await stopProcess(backend);
  };
}
