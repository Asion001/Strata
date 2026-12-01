// ESLint (`npm run lint`): the recommended rules for JavaScript, TypeScript
// and Svelte. svelte-check (`npm run check`) does the type checking.
import js from '@eslint/js';
import svelte from 'eslint-plugin-svelte';
import globals from 'globals';
import ts from 'typescript-eslint';
import svelteConfig from './svelte.config.js';

export default ts.config(
  js.configs.recommended,
  ...ts.configs.recommended,
  ...svelte.configs.recommended,
  {
    languageOptions: { globals: { ...globals.browser, ...globals.node } },
    rules: {
      // `catch {}` is used on purpose (best-effort storage, optional APIs).
      'no-empty': ['error', { allowEmptyCatch: true }],
      // The app is always served at / (no `paths.base`): links need no resolve().
      'svelte/no-navigation-without-resolve': 'off',
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_', varsIgnorePattern: '^_', caughtErrors: 'none' }],
      // Effects read values only to track them (`sub;`, `void a, b`), and
      // handlers chain with commas: deliberate here.
      '@typescript-eslint/no-unused-expressions': 'off',
      // Reported, not failing: `any` at untyped library edges (pdf.js), and
      // plain Sets/Maps kept non-reactive on purpose.
      '@typescript-eslint/no-explicit-any': 'warn',
      'svelte/prefer-svelte-reactivity': 'warn'
    }
  },
  {
    files: ['**/*.svelte', '**/*.svelte.ts', '**/*.svelte.js'],
    languageOptions: {
      parserOptions: { projectService: true, extraFileExtensions: ['.svelte'], parser: ts.parser, svelteConfig }
    }
  },
  {
    ignores: ['build/', '.svelte-kit/', 'static/', 'coverage/', 'test-results/', 'playwright-report/', 'src/lib/openapi.d.ts']
  }
);
