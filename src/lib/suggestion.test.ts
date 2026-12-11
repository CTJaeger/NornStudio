import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findSuggestion, stripSuggestion } from './suggestion.ts';

test('the reply at the end is found and taken out', () => {
	const text = 'Fertig. Soll ich bauen?\n\n<norn-reply>Ja, bauen</norn-reply>\n';
	assert.equal(findSuggestion(text), 'Ja, bauen');
	assert.equal(stripSuggestion(text), 'Fertig. Soll ich bauen?');
});

test('a half-arrived tag never shows', () => {
	for (const part of ['<no', '<norn-reply', '<norn-reply>', '<norn-reply>Ja, b', '<norn-reply>Ja</norn']) {
		assert.equal(stripSuggestion(`Fertig.\n\n${part}`), 'Fertig.');
	}
});

test('other text stays as it is', () => {
	for (const text of ['a < b', 'x <', '<b>fett</b> ', 'List<int> x\n']) {
		assert.equal(stripSuggestion(text), text);
		assert.equal(findSuggestion(text), null);
	}
});

test('a tag in the middle is no proposal, nor is an empty or long one', () => {
	assert.equal(findSuggestion('<norn-reply>Ja</norn-reply> und weiter'), null);
	assert.equal(findSuggestion('<norn-reply> </norn-reply>'), null);
	assert.equal(findSuggestion('<norn-reply>Läuft. Passt das so?</norn-reply>'), null);
	assert.equal(findSuggestion(`<norn-reply>${'x'.repeat(200)}</norn-reply>`), null);
});
