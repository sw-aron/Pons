import assert from 'node:assert/strict';
import { test } from 'node:test';
import { needsPassword } from './passwordRules.ts';

test('commands that read a password are caught', () => {
  for (const c of [
    'sudo port install foo',
    'sudo -v',
    '/usr/bin/sudo ls',
    'FOO=1 sudo make install',
    'brew update && sudo softwareupdate -i -a',
    'cd /tmp; sudo rm -rf x',
    'echo hi | sudo tee /etc/hosts',
    'npm ci\nsudo npm i -g pons',
    'su - admin',
    'doas reboot',
    'passwd',
    'time sudo du -sh /',
    'if true; then sudo ls; fi',
    'echo $(sudo cat /etc/sudoers)',
  ]) assert.equal(needsPassword(c), true, c);
});

test('ordinary commands are not', () => {
  for (const c of [
    'npm test',
    'cargo build --release',
    'grep sudo /etc/sudoers.d/x',
    'echo "use sudo later"',
    'brew install sudo-prompt',
    'git log --author=su',
    'pons chat run',
    '',
  ]) assert.equal(needsPassword(c), false, c);
});
