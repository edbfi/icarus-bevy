'use strict';

const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {spawnSync} = require('node:child_process');

const launcher = path.resolve(__dirname, '../../.agents/rea/rea.sh');

function fixture(t, {
  lines = [], minimum = '21', javaHome, ghidraInstallDir = 'ghidra', ghidraRoot,
  projectGhidra = false, projectJdk = false, projectPcap = false,
  sharedGhidra = false, tsharkCommand, capinfosCommand,
} = {}) {
  const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'icarus-rea-launcher-'));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  function write(relative, content, executable = false) {
    const file = path.join(root, relative);
    fs.mkdirSync(path.dirname(file), {recursive: true});
    fs.writeFileSync(file, content, {mode: executable ? 0o755 : 0o644});
  }
  function writeGhidra(relative) {
    write(`${relative}/support/analyzeHeadless`, '');
    write(`${relative}/Ghidra/application.properties`, `application.java.min=${minimum}\n`);
  }
  fs.mkdirSync(path.join(root, '.agents/rea'), {recursive: true});
  fs.copyFileSync(launcher, path.join(root, '.agents/rea/rea.sh'));
  write('.agents/rea/node_modules/rea-agents/scripts/rea.mjs', '');
  write('brew/bin/brew', '#!/bin/sh\nexit 1\n', true);
  write('brew/bin/node', `#!/bin/sh
printf '%s\\n' "$@" "\${JAVA_HOME:-unset}" "\${GHIDRA_INSTALL_DIR:-unset}" \\
  "\${REA_TSHARK_COMMAND:-unset}" "\${REA_CAPINFOS_COMMAND:-unset}"
`, true);
  if (ghidraInstallDir) writeGhidra(ghidraInstallDir);
  if (ghidraRoot) writeGhidra(`${ghidraRoot}/current`);
  if (projectGhidra) {
    writeGhidra('.agents/rea/ghidra/release');
    fs.symlinkSync('release', path.join(root, '.agents/rea/ghidra/current'));
  }
  if (projectJdk) write('.agents/rea/jdk/bin/java', '', true);
  if (projectPcap) {
    write('.agents/rea/wireshark/bin/tshark', '', true);
    write('.agents/rea/wireshark/bin/capinfos', '', true);
  }
  if (sharedGhidra) writeGhidra('shared/rea-ghidra/current');
  for (const line of lines) write(`brew/opt/${line}/libexec/bin/java`, '', true);
  const env = {
    PATH: `${root}/brew/bin:/usr/bin:/bin`,
    XDG_DATA_HOME: path.join(root, 'shared'),
  };
  if (ghidraInstallDir) env.GHIDRA_INSTALL_DIR = path.join(root, ghidraInstallDir);
  if (ghidraRoot) env.REA_GHIDRA_ROOT = path.join(root, ghidraRoot);
  if (javaHome !== undefined) env.JAVA_HOME = javaHome;
  if (tsharkCommand !== undefined) env.REA_TSHARK_COMMAND = tsharkCommand;
  if (capinfosCommand !== undefined) env.REA_CAPINFOS_COMMAND = capinfosCommand;
  const result = spawnSync('/bin/bash', [path.join(root, '.agents/rea/rea.sh'), 'doctor'],
    {env, encoding: 'utf8', timeout: 5000});
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr);
  const [entry, command, selected, ghidra, tshark, capinfos] = result.stdout.trim().split('\n');
  assert.equal(entry, path.join(root, '.agents/rea/node_modules/rea-agents/scripts/rea.mjs'));
  assert.equal(command, 'doctor');
  return {root, selected, ghidra, tshark, capinfos};
}

test('REA launcher uses an installed newer versioned JDK when exact and unversioned are absent', t => {
  const {root, selected} = fixture(t, {lines: ['openjdk@17', 'openjdk@25', 'openjdk@26']});
  assert.equal(selected, path.join(root, 'brew/opt/openjdk@25/libexec'));
});

test('REA launcher prefers Ghidra minimum and then the unversioned Homebrew JDK', t => {
  let result = fixture(t, {lines: ['openjdk@21', 'openjdk', 'openjdk@25']});
  assert.equal(result.selected, path.join(result.root, 'brew/opt/openjdk@21/libexec'));
  result = fixture(t, {lines: ['openjdk', 'openjdk@25']});
  assert.equal(result.selected, path.join(result.root, 'brew/opt/openjdk/libexec'));
});

test('REA launcher preserves explicit JAVA_HOME', t => {
  assert.equal(fixture(t, {lines: ['openjdk@25'], projectJdk: true, javaHome: '/authored/jdk'}).selected,
    '/authored/jdk');
});

test('REA launcher leaves missing or too-old JDKs for provider diagnosis', t => {
  for (const options of [{}, {lines: ['openjdk@17']}, {lines: ['openjdk@25'], minimum: 'invalid'}]) {
    assert.equal(fixture(t, options).selected, 'unset');
  }
});

test('REA launcher selects project-local Ghidra, JDK, and packet tools', t => {
  const result = fixture(t, {
    ghidraInstallDir: null, projectGhidra: true, projectJdk: true, projectPcap: true,
    sharedGhidra: true, lines: ['openjdk@21'],
  });
  assert.equal(result.ghidra, path.join(result.root, '.agents/rea/ghidra/release'));
  assert.equal(result.selected, path.join(result.root, '.agents/rea/jdk'));
  assert.equal(result.tshark, path.join(result.root, '.agents/rea/wireshark/bin/tshark'));
  assert.equal(result.capinfos, path.join(result.root, '.agents/rea/wireshark/bin/capinfos'));
});

test('REA launcher honors Ghidra overrides before project-local discovery', t => {
  let result = fixture(t, {ghidraInstallDir: 'explicit', ghidraRoot: 'override', projectGhidra: true});
  assert.equal(result.ghidra, path.join(result.root, 'explicit'));
  result = fixture(t, {ghidraInstallDir: null, ghidraRoot: 'override', projectGhidra: true});
  assert.equal(result.ghidra, path.join(result.root, 'override/current'));
});

test('REA launcher falls back to shared Ghidra when project-local Ghidra is absent', t => {
  const result = fixture(t, {ghidraInstallDir: null, sharedGhidra: true});
  assert.equal(result.ghidra, path.join(result.root, 'shared/rea-ghidra/current'));
});

test('REA launcher applies tshark and capinfos overrides independently', t => {
  let result = fixture(t, {projectPcap: true, tsharkCommand: '/authored/tshark'});
  assert.equal(result.tshark, '/authored/tshark');
  assert.equal(result.capinfos, path.join(result.root, '.agents/rea/wireshark/bin/capinfos'));
  result = fixture(t, {projectPcap: true, capinfosCommand: '/authored/capinfos'});
  assert.equal(result.tshark, path.join(result.root, '.agents/rea/wireshark/bin/tshark'));
  assert.equal(result.capinfos, '/authored/capinfos');
});

test('REA launcher shares the main checkout installs with a worktree, preferring its own', t => {
  const main = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'icarus-rea-worktree-'));
  t.after(() => fs.rmSync(main, {recursive: true, force: true}));
  const env = {PATH: `${main}/bin:/usr/bin:/bin`, HOME: main};
  function write(file, content) {
    fs.mkdirSync(path.dirname(file), {recursive: true});
    fs.writeFileSync(file, content, {mode: 0o755});
  }
  function git(...args) {
    const result = spawnSync('git', ['-C', main, '-c', 'user.name=t', '-c', 'user.email=t@localhost', ...args],
      {env, encoding: 'utf8'});
    assert.equal(result.status, 0, result.stderr);
  }
  function run(root) {
    const result = spawnSync('/bin/bash', [path.join(root, '.agents/rea/rea.sh'), 'mcp'],
      {env, encoding: 'utf8', timeout: 5000});
    return {...result, lines: result.stdout.trim().split('\n')};
  }
  const install = root => {
    write(path.join(root, '.agents/rea/node_modules/rea-agents/scripts/rea.mjs'), '');
    write(path.join(root, '.agents/rea/node_modules/rea-agents/package.json'), '{\n  "version": "1.0.0"\n}\n');
  };
  const tree = path.join(main, 'tree');
  write(path.join(main, 'bin/node'), '#!/bin/sh\nprintf "%s\\n" "$1" "$PWD" "$JAVA_HOME" "$REA_TSHARK_COMMAND" "$GHIDRA_INSTALL_DIR"\n');
  write(path.join(main, '.agents/rea/rea.sh'), fs.readFileSync(launcher));
  write(path.join(main, '.agents/rea/package.json'), '{"dependencies": {"rea-agents": "2.0.0"}}\n');
  git('init', '-q');
  git('add', '.agents');
  git('commit', '-qm', 'launcher');
  git('worktree', 'add', '-q', tree);

  assert.equal(run(tree).status, 1);
  install(main);
  write(path.join(main, '.agents/rea/jdk/bin/java'), '');
  write(path.join(main, '.agents/rea/wireshark/bin/tshark'), '');
  write(path.join(main, '.agents/rea/ghidra/release/support/analyzeHeadless'), '');
  fs.symlinkSync('release', path.join(main, '.agents/rea/ghidra/current'));
  fs.mkdirSync(path.join(tree, '.agents/rea/jdk'));
  const shared = run(tree);
  assert.deepEqual(shared.lines, [
    path.join(main, '.agents/rea/node_modules/rea-agents/scripts/rea.mjs'), tree,
    path.join(main, '.agents/rea/jdk'), path.join(main, '.agents/rea/wireshark/bin/tshark'),
    path.join(main, '.agents/rea/ghidra/release'),
  ]);
  assert.match(shared.stderr, /using REA 1\.0\.0 .*\n.*pins REA 2\.0\.0/);
  install(tree);
  assert.equal(run(tree).lines[0], path.join(tree, '.agents/rea/node_modules/rea-agents/scripts/rea.mjs'));
});
