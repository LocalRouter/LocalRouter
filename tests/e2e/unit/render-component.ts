import { build } from 'esbuild'
import { createRequire } from 'node:module'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('../../..', import.meta.url))

/** Load a component as the app builds it and render it to HTML. Effects do not run. */
export async function componentRenderer(file: string, name: string): Promise<(props: object) => string> {
  const result = await build({
    stdin: {
      contents: `
        import { createElement } from 'react'
        import { renderToStaticMarkup } from 'react-dom/server'
        import { ${name} } from './${file}'
        export const render = props => renderToStaticMarkup(createElement(${name}, props))`,
      resolveDir: ROOT,
      loader: 'ts',
    },
    bundle: true,
    write: false,
    platform: 'node',
    format: 'cjs',
    jsx: 'automatic',
    alias: { '@': path.join(ROOT, 'src') },
    loader: { '.svg': 'dataurl', '.png': 'dataurl' },
    logLevel: 'silent',
  })
  const module = { exports: {} as { render: (props: object) => string } }
  new Function('module', 'exports', 'require', result.outputFiles[0].text)(module, module.exports, createRequire(import.meta.url))
  return module.exports.render
}
