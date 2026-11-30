import type { FastifyPluginAsync, FastifyRequest } from 'fastify'
import type { CheckgateClientOptions } from '@checkgate/node'
import type {
  CheckgateClientLike, ContextExtractor, RequestFlags as CoreRequestFlags, RequestFlagsOptions, StartOptions,
  startCheckgate as coreStartCheckgate, stopCheckgate as coreStopCheckgate,
} from './index'

declare module 'fastify' {
  interface FastifyInstance {
    /** The shared CheckgateClient. */
    checkgate: CheckgateClientLike
  }
  interface FastifyRequest {
    /** The flags of this request's user. */
    checkgate: CoreRequestFlags
  }
}

interface CommonOptions extends RequestFlagsOptions, Omit<StartOptions, 'logger'> {
  /**
   * Returns the request's `{ key, attributes }`. Called once per request, on
   * the first evaluation. Default: `{ key: request.user.id }`, else anonymous.
   */
  context?: ContextExtractor<FastifyRequest>
  /** Must be below Fastify's `pluginTimeout` (10 s by default). */
  readyTimeoutMs?: number
}

type CheckgatePlugin = FastifyPluginAsync<checkgatePlugin.CheckgatePluginOptions>

// The module is CommonJS and `module.exports` IS the plugin (with `default`,
// `checkgatePlugin`, `startCheckgate` and `stopCheckgate` as properties), so
// it is declared with `export =`: under NodeNext an ES module's default
// import of a CommonJS module is `module.exports`, and an `export default`
// declaration would type it as the namespace object instead (#83).
declare namespace checkgatePlugin {
  export type RequestFlags = CoreRequestFlags

  export type CheckgatePluginOptions =
    | (CommonOptions & { client: CheckgateClientLike; clientOptions?: never })
    | (CommonOptions & { clientOptions: CheckgateClientOptions; client?: never })

  /** The plugin (the same function as the module itself). */
  export const checkgatePlugin: CheckgatePlugin
  export { checkgatePlugin as default }
  export const startCheckgate: typeof coreStartCheckgate
  export const stopCheckgate: typeof coreStopCheckgate
}

/**
 * Connects while the plugin loads (so `ready()` / `listen()` wait for it, up
 * to `readyTimeoutMs`) and disconnects in `onClose`.
 *
 * Every import form works: `import checkgatePlugin from` (default),
 * `import { checkgatePlugin } from` (named) and `require()`.
 */
declare function checkgatePlugin(...args: Parameters<CheckgatePlugin>): ReturnType<CheckgatePlugin>

export = checkgatePlugin
