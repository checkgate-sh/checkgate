// Writes gzip and Brotli copies of the built dashboard's text assets next to
// them (v0.3.0 M8), so the server can send them compressed without
// compressing per request (tower-http ServeDir precompressed files).
// Fonts and images are already compressed. Runs under Bun or Node.
import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { brotliCompressSync, constants, gzipSync } from 'node:zlib'

const root = new URL('../../server/public/', import.meta.url).pathname
const TEXT = /\.(js|mjs|css|html|svg|json|txt|map)$/
const MIN = 1024
let files = 0
let before = 0
let after = 0
function walk(dir) {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    const st = statSync(path)
    if (st.isDirectory()) { walk(path); continue }
    if (!TEXT.test(name) || st.size < MIN) continue
    const body = readFileSync(path)
    const br = brotliCompressSync(body, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } })
    writeFileSync(`${path}.gz`, gzipSync(body, { level: 9 }))
    writeFileSync(`${path}.br`, br)
    files += 1
    before += body.length
    after += br.length
  }
}
walk(root)
console.log(`precompressed ${files} files: ${(before / 1024).toFixed(0)} KiB → ${(after / 1024).toFixed(0)} KiB (br)`)
