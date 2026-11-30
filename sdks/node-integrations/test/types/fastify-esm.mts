// Fastify plugin imports from a TypeScript ES module (NodeNext): the default
// and the named import both register (#83).
import Fastify from 'fastify'
import checkgate, { checkgatePlugin, startCheckgate, stopCheckgate, type CheckgatePluginOptions, type RequestFlags } from '@checkgate/node-integrations/fastify'
import * as namespace from '@checkgate/node-integrations/fastify'
import { createTestClient } from '@checkgate/node-integrations'

export async function esmApp(): Promise<void> {
  const client = createTestClient({ 'new-ui': true })
  const app = Fastify()
  const options: CheckgatePluginOptions = { client, readyTimeoutMs: 3000 }
  await app.register(checkgate, options)
  await app.register(checkgate, { clientOptions: { serverUrl: 'http://localhost:3000' } })
  await app.register(checkgatePlugin, { client, context: (request) => ({ key: String(request.headers['x-user'] ?? '') }) })
  await app.register(namespace.default, { client })
  await app.register(checkgate.checkgatePlugin, { client })
  app.get('/', async (request) => {
    const flags: RequestFlags = request.checkgate
    return { on: flags.isEnabled('new-ui'), shared: app.checkgate.isReady() }
  })
  await startCheckgate(client)
  stopCheckgate(client)
}
