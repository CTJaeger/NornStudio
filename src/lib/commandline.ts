/**
 * A command's words as the one line a person would type. For reading only:
 * what runs is the list of words, never this text.
 */
const PLAIN = /^[A-Za-z0-9_@%+=:,./\\~-]+$/;

export function commandLine(argv: readonly string[]): string {
	return argv
		.map((word) => (PLAIN.test(word) ? word : `"${word.replace(/(["\\])/g, '\\$1')}"`))
		.join(' ');
}
