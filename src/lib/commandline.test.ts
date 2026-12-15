import { test } from 'node:test';
import assert from 'node:assert/strict';
import { commandLine } from './commandline.ts';

test('plain words stand as they are', () => {
	assert.equal(
		commandLine(['curl', '-sS', '-m', '10', 'http://10.0.0.5:8080/v1/models']),
		'curl -sS -m 10 http://10.0.0.5:8080/v1/models'
	);
	assert.equal(commandLine(['dotnet', 'build', 'src\\App.sln']), 'dotnet build src\\App.sln');
});

test('a word that a shell would read differently shows its borders', () => {
	assert.equal(commandLine(['git', 'commit', '-m', 'fix the list']), 'git commit -m "fix the list"');
	assert.equal(commandLine(['echo', '']), 'echo ""');
	assert.equal(commandLine(['echo', 'a"b', 'x;y', 'a&b']), 'echo "a\\"b" "x;y" "a&b"');
	assert.equal(commandLine(['cmd', '/c', 'dir & del x']), 'cmd /c "dir & del x"');
});
