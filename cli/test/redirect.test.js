// A real HTTP redirect: the CLI must not send the token to the target.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import http from 'node:http'
import { fetchFlagsFromApi } from '../src/source.js'

function listen(handler) {
  return new Promise((resolve) => {
    const srv = http.createServer(handler)
    srv.listen(0, '127.0.0.1', () => resolve(srv))
  })
}

test('a 307 to another host is refused and the token never reaches it', async () => {
  const seen = []
  const target = await listen((req, res) => {
    seen.push(req.headers.authorization ?? null)
    res.writeHead(200, { 'content-type': 'application/json' }).end('[]')
  })
  const { port: targetPort } = target.address()
  const origin = await listen((req, res) => {
    res.writeHead(307, { location: `http://localhost:${targetPort}${req.url}` }).end()
  })
  const { port } = origin.address()
  try {
    await assert.rejects(
      fetchFlagsFromApi({ url: `http://127.0.0.1:${port}`, env: 'env-1', token: 'pat_redirect_secret' }),
      (e) => e.code === 'redirect' && /HTTP 307/.test(e.message),
    )
    assert.deepEqual(seen, [], 'the redirect target must not be contacted')
  } finally {
    origin.close()
    target.close()
  }
})
