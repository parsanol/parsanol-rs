# parsanol/browser (was `@parsanol/wasm`)

The standalone `@parsanol/wasm` npm package is retired: the wasm tier ships
in the **`parsanol`** npm package (parsanol-ts), whose `parsanol/browser`
entry is this web build — `initialize` (default export), `PargArtifactJs`,
`compileSource`, and `PargRuntime`. `parsanol` is the single npm package for
both the Node runtime and the browser build.

Parsanol PEG parser — WebAssembly bindings (checksummed
parsanol-tree/v2 artifacts; parse, shape, recovery, bindings,
schema types).

## Browser

```js
import initialize, { PargArtifactJs } from "parsanol/browser";
await initialize(); // fetches parsanol_bg.wasm next to the module
const parg = new PargArtifactJs(artifactJson);
const bound = parg.parseAndBind("identifier", "iso 12345");
```

## Node

```js
import { PargRuntime } from "parsanol";
const rt = PargRuntime.load("identifier", undefined, artifactDir);
const bound = rt.parseAndBind("iso 12345");
```

## Notes

- The engine is built with an 8MiB wasm stack
  (`-C link-arg=-zstack-size=8388608`) so deep-recursive parses abort
  with the typed `CallDepthLimitExceeded` instead of trapping.
- `parseAndBind` returns `{}` when the entry declares no
  `bindings` block — the parse succeeded, nothing was bound.
- The async bootstrap is the package DEFAULT export
  (`initialize(module_or_path?)`); `setPanicHook` installs the panic
  hook directly and is called by the bootstrap.
