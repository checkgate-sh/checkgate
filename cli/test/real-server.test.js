// The CLI against a real Checkgate server with a service-account token
// (v0.3.0): `typegen` reads the flags of an environment its project role
// covers, `--check` round-trips, and an environment of a project it has no
// role in is refused with an access error (exit 1), never an empty file.
//
// Skipped unless scripts/service-token-e2e.sh prepared the server:
//   CHECKGATE_E2E_URL            server base URL
//   CHECKGATE_E2E_SERVICE_TOKEN  read_only token of a service account (viewer)
//   CHECKGATE_E2E_ENV            an environment of its project, with a flag
//   CHECKGATE_E2E_FLAG           that flag's key
//   CHECKGATE_E2E_OTHER_ENV      an environment of another project

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

const BIN = fileURLToPath(new URL('../bin/checkgate.js', import.meta.url))
const E = process.env
const skip = E.CHECKGATE_E2E_URL && E.CHECKGATE_E2E_SERVICE_TOKEN && E.CHECKGATE_E2E_ENV && E.CHECKGATE_E2E_FLAG && E.CHECKGATE_E2E_OTHER_ENV
  ? false
  : 'CHECKGATE_E2E_* not set; run scripts/service-token-e2e.sh'
const CLEAN = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith('CHECKGATE_')))

function cli(args, env = {}) {
  return new Promise(resolve => {
    const child = spawn(process.execPath, [BIN, ...args], { env: { ...CLEAN, ...env } })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', d => { stdout += d })
    child.stderr.on('data', d => { stderr += d })
    child.on('close', code => resolve({ code, stdout, stderr }))
  })
}

test('typegen with a service-account token, within its project role', { skip }, async () => {
  const dir = await mkdtemp(join(tmpdir(), 'checkgate-cli-sa-'))
  try {
    const out = join(dir, 'flags.ts')
    const env = { CHECKGATE_URL: E.CHECKGATE_E2E_URL, CHECKGATE_TOKEN: E.CHECKGATE_E2E_SERVICE_TOKEN }
    const made = await cli(['typegen', '--lang', 'ts', '--env', E.CHECKGATE_E2E_ENV, '-o', out], env)
    assert.equal(made.code, 0, made.stderr)
    const text = await readFile(out, 'utf8')
    assert.ok(text.includes(E.CHECKGATE_E2E_FLAG), text)
    assert.ok(!text.includes(E.CHECKGATE_E2E_SERVICE_TOKEN), 'the token is never written')
    assert.ok(!made.stderr.includes(E.CHECKGATE_E2E_SERVICE_TOKEN), 'nor logged')

    const checked = await cli(['typegen', '--lang', 'ts', '--env', E.CHECKGATE_E2E_ENV, '-o', out, '--check'], env)
    assert.equal(checked.code, 0, checked.stderr)

    // Another project: no role there, so no access (exit 1, nothing written).
    const other = join(dir, 'other.ts')
    const refused = await cli(['typegen', '--lang', 'ts', '--env', E.CHECKGATE_E2E_OTHER_ENV, '-o', other, '--json'], env)
    assert.equal(refused.code, 1, refused.stdout + refused.stderr)
    const result = JSON.parse(refused.stdout)
    assert.equal(result.status, 'error')
    assert.equal(result.error.code, 'auth')
    await assert.rejects(readFile(other, 'utf8'))
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
