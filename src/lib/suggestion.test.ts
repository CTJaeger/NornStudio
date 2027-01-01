import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findSuggestion, findSuggestions, stripSuggestion } from './suggestion.ts';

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

test('an answer that asks nothing gets no proposal', () => {
	const said = '<norn-reply>Ja, der Server läuft jetzt</norn-reply>';
	assert.equal(findSuggestion(`Der Server ist erreichbar.\n\n${said}`), null);
	assert.equal(findSuggestion(said), null);
	assert.equal(findSuggestion(`Welche Variante?\n\n- A\n- B\n\n<norn-reply>A</norn-reply>`), 'A');
	assert.equal(findSuggestion(`Passt das?${' Mehr Text.'.repeat(40)}\n<norn-reply>Ja</norn-reply>`), null);
});

test('a tag in the middle is no proposal, nor is an empty or long one', () => {
	assert.equal(findSuggestion('<norn-reply>Ja</norn-reply> und weiter'), null);
	assert.equal(findSuggestion('<norn-reply> </norn-reply>'), null);
	assert.equal(findSuggestion('Gut? <norn-reply> </norn-reply>'), null);
	assert.equal(findSuggestion('Gut? <norn-reply>Läuft. Passt das so?</norn-reply>'), null);
	assert.equal(findSuggestion(`Gut? <norn-reply>${'x'.repeat(200)}</norn-reply>`), null);
});

test('a draft that speaks another language than the question is dropped', () => {
	// The 2026-12-17 report: German draft hints under an English question
	// despite the interface-language instruction in the system prompt.
	assert.equal(
		findSuggestion('Shall I start with L1?\n\n<norn-reply>Ja, leg mit L1 los</norn-reply>'),
		null
	);
	// Same language on both sides stays.
	assert.equal(
		findSuggestion('Shall I start with L1?\n\n<norn-reply>Yes, start with L1</norn-reply>'),
		'Yes, start with L1'
	);
	assert.equal(
		findSuggestion('Soll ich mit L1 anfangen?\n\n<norn-reply>Ja, leg mit L1 los</norn-reply>'),
		'Ja, leg mit L1 los'
	);
});

test('several replies at the end are all found, at most three', () => {
	const asked = 'Welche Variante soll ich bauen?\n\n';
	const two = `${asked}<norn-reply>Variante A</norn-reply>\n<norn-reply>Variante B</norn-reply>`;
	assert.deepEqual(findSuggestions(two), ['Variante A', 'Variante B']);
	assert.equal(findSuggestion(two), 'Variante A');
	assert.equal(stripSuggestion(two), 'Welche Variante soll ich bauen?');
	const many = `${asked}${['A', 'B', 'B', 'C', 'D'].map((r) => `<norn-reply>${r}</norn-reply>`).join('')}`;
	assert.deepEqual(findSuggestions(many), ['A', 'B', 'C']);
	// One that is a question itself drops out, the others stay.
	assert.deepEqual(findSuggestions(`${asked}<norn-reply>Welche?</norn-reply><norn-reply>Ja</norn-reply>`), ['Ja']);
	// A tag in the middle of the answer is no reply at its end.
	assert.deepEqual(findSuggestions(`<norn-reply>A</norn-reply> Passt das?`), []);
	assert.deepEqual(findSuggestions('Fertig.'), []);
});

test('a reply that is only a letter takes the name of its choice', () => {
	const text = [
		'## Die drei Vorschläge',
		'- **A — Klassisch & seriös** (`.norn/mockups/mockup-a.html`)',
		'  Helles Papier-Design.',
		'- **B — Modern & dunkel** (`b.html`)',
		'- **C — Magazin / Katalog**',
		'',
		'Welche Richtung soll ich ausbauen?',
		'',
		'<norn-reply>A</norn-reply><norn-reply>B</norn-reply><norn-reply>C</norn-reply>'
	].join('\n');
	assert.deepEqual(findSuggestions(text), ['A — Klassisch & seriös', 'B — Modern & dunkel', 'C — Magazin / Katalog']);
	assert.deepEqual(findSuggestions('1. Tabs\n2) Spaces\n\nWas nehmen wir?\n<norn-reply>1</norn-reply><norn-reply>2</norn-reply>'), ['1 — Tabs', '2 — Spaces']);
	assert.deepEqual(findSuggestions('### Variante B: Dunkel\n\nPasst das?\n<norn-reply>B</norn-reply>'), ['B — Dunkel']);
	// No such line: the reply stays. Words are never renamed.
	assert.deepEqual(findSuggestions('A oder B?\n<norn-reply>A</norn-reply>'), ['A']);
	assert.deepEqual(findSuggestions('- Ja: bauen\n\nBauen?\n<norn-reply>Ja</norn-reply>'), ['Ja']);
});
