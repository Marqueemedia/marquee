/**
 * Parallel incremental Vue + TypeScript typechecker for `ui/`.
 *
 * Runs `tsconfig.app.json`, `tsconfig.vitest.json`, and `tsconfig.node.json`
 * concurrently using `vue-tsc --noEmit` with per-project `.tsbuildinfo` caches
 * stored under `node_modules/.tmp/`. Output is buffered per project so errors
 * never interleave across processes.
 */
import { spawn } from 'node:child_process'
import { mkdirSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const uiDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
mkdirSync(path.join(uiDir, 'node_modules', '.tmp'), { recursive: true })

const vueTscBin = path.join(
  uiDir,
  'node_modules',
  '.bin',
  process.platform === 'win32' ? 'vue-tsc.cmd' : 'vue-tsc',
)

const projects = ['tsconfig.app.json', 'tsconfig.vitest.json', 'tsconfig.node.json']

function runProject(project) {
  return new Promise((resolve) => {
    const child = spawn(vueTscBin, ['-p', project, '--noEmit'], {
      cwd: uiDir,
      stdio: ['ignore', 'pipe', 'pipe'],
      shell: process.platform === 'win32',
    })
    let out = ''
    child.stdout.on('data', (chunk) => {
      out += chunk.toString()
    })
    child.stderr.on('data', (chunk) => {
      out += chunk.toString()
    })
    child.on('close', (code) => {
      resolve({ project, code: code ?? 1, out })
    })
    child.on('error', (err) => {
      resolve({ project, code: 1, out: `${out}${err.message}\n` })
    })
  })
}

const results = await Promise.all(projects.map(runProject))
let failed = false
for (const { project, code, out } of results) {
  if (code !== 0) {
    failed = true
    process.stderr.write(`\n[typecheck] ${project} failed (exit ${code}):\n${out}`)
  } else if (out.trim()) {
    process.stdout.write(out)
  }
}

if (failed) {
  process.exit(1)
}
