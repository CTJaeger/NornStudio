import { test } from 'node:test';
import assert from 'node:assert/strict';
import { settledProse } from './paragraphs.ts';

test('a paragraph shows when the next one starts', () => {
	assert.equal(settledProse('Erster Absatz, noch'), '');
	assert.equal(settledProse('Erster Absatz.\n'), '');
	assert.equal(settledProse('Erster Absatz.\n\nZwei'), 'Erster Absatz.');
	assert.equal(settledProse('Eins.\n\nZwei.\n\nDr'), 'Eins.\n\nZwei.');
});

test('a list stays together until it ends', () => {
	assert.equal(settledProse('Text.\n\n- a\n- b\n- c'), 'Text.');
	assert.equal(settledProse('Text.\n\n- a\n- b\n\nWeiter'), 'Text.\n\n- a\n- b');
});

test('a code block never shows half', () => {
	const open = 'So:\n\n```js\nconst a = 1;\n\nconst b = 2;\n';
	assert.equal(settledProse(open), 'So:');
	assert.equal(settledProse(`${open}\`\`\`\n\nDanach`), `${open}\`\`\``);
	assert.equal(settledProse('~~~\n```\n\nx\n~~~\n\nEnde'), '~~~\n```\n\nx\n~~~');
});
