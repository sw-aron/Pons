// For tests of modules that import others the way the app does: without
// `.ts`, and some that only work in the app (`mocks`: specifier -> source).

import { registerHooks } from 'node:module';

export function useModules(mocks) {
  return registerHooks({
    resolve(specifier, context, next) {
      if (Object.hasOwn(mocks, specifier)) {
        return { url: `data:text/javascript,${encodeURIComponent(mocks[specifier])}`, shortCircuit: true };
      }
      const ours = context.parentURL?.endsWith('.ts') && /^\.\/\w+$/.test(specifier);
      return next(ours ? `${specifier}.ts` : specifier, context);
    },
  });
}
