// Regenerates src/generated from the Codama IDL (written by the program's build.rs).
import { readFileSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createFromJson } from 'codama';
import { renderVisitor } from '@codama/renderers-js';

const root = fileURLToPath(new URL('..', import.meta.url));
const idl = readFileSync(new URL('../../../idl/codama.json', import.meta.url), 'utf8');
const out = `${root}src/generated`;
rmSync(out, { recursive: true, force: true });
await createFromJson(idl).accept(renderVisitor(out, { formatCode: true, generatedFolder: '.', importExtension: 'js', syncPackageJson: false }));
console.log(`generated ${out}`);
