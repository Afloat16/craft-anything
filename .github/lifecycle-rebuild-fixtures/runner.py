"""Validate only two corrected rebuild fixtures on one immutable candidate.

All platforms run format, two exact AI regressions and strict AI Clippy. Linux
also removes each corresponding production guard separately, verifies its first
panic, restores the exact source, and reruns that same test. No other controls run.
"""

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError('Cannot load ' + name)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    sys.stdout.reconfigure(encoding='utf-8', errors='replace')
    sys.stderr.reconfigure(encoding='utf-8', errors='replace')
    harness = Path(__file__).resolve().parent
    helper = load_module('source_guard', harness / 'source_guard.py')
    controls = load_module('control_parser', harness / 'control_parser.py')
    manifest_path = harness / 'case.json'
    manifest = json.loads(manifest_path.read_text(encoding='utf-8'))
    source, tree, parent = manifest['source'], manifest['tree'], manifest['parent']
    baseline = manifest['baseline']
    mode = sys.argv[1]
    helper.require(mode in ('linux', 'windows', 'macos'), 'Unknown runner mode')
    helper.require(os.environ['RUNNER_OS'] == {'linux': 'Linux', 'windows': 'Windows', 'macos': 'macOS'}[mode], 'Unexpected host platform')
    helper.require(os.environ['LIFECYCLE_SOURCE_SHA'] == source and os.environ['LIFECYCLE_SOURCE_TREE'] == tree, 'Candidate pin mismatch')
    root = Path.cwd().resolve()
    temporary = Path(os.environ['RUNNER_TEMP']).resolve()
    helper.require(harness.is_relative_to(temporary) and not harness.is_relative_to(root), 'Harness must be outside source')
    logs = Path(os.environ['LIFECYCLE_LOG_DIR']).resolve()
    helper.require(logs.is_relative_to(temporary) and not logs.is_relative_to(root), 'Logs must be outside source')
    logs.mkdir(parents=True, exist_ok=True)
    report = {'source': source, 'tree': tree, 'parent': parent, 'baseline': baseline, 'mode': mode,
              'commands': [], 'negative': [], 'restored_positive': [],
              'fixture_only_proof': False, 'passed': False}
    checkout = None
    try:
        helper.source_guard(source, tree, 'checkout', full=False)
        helper.prepare_fonts(root, temporary)
        helper.source_guard(source, tree, 'bootstrap-complete')
        rustc = helper.capture('rustc', '--version', '--verbose')
        helper.require(rustc.splitlines()[0].startswith('rustc ' + helper.TOOLCHAIN + ' '), 'Unexpected Rust compiler')
        print('TOOLCHAIN', rustc, helper.capture('cargo', '--version'), sep='\n', flush=True)
        changed = helper.git('diff', '--name-only', '--no-renames', baseline, source).splitlines()
        path = manifest['changed_file']
        helper.require(changed == [path], 'Candidate changes more than the specified fixture file')
        helper.require(helper.git('rev-parse', parent + '^{tree}') == manifest['parent_tree'], 'Parent tree mismatch')
        helper.require(helper.git('rev-parse', baseline + '^{tree}') == manifest['baseline_tree'], 'Baseline tree mismatch')
        helper.require(helper.git('rev-parse', 'HEAD^') == parent, 'Unexpected candidate parent')
        subprocess.run(['git', 'merge-base', '--is-ancestor', baseline, source], cwd=root, check=True)
        old = subprocess.check_output(['git', 'show', baseline + ':' + path], cwd=root)
        current = (root / path).read_bytes()
        wanted = old
        helper.require(len(manifest['fixture_setups']) == 2, 'Expected exactly two fixture corrections')
        for setup in manifest['fixture_setups']:
            before, after = (setup[key].encode('utf-8') for key in ('before', 'after'))
            helper.require(wanted.count(before) == 1, 'Fixture correction must match exactly once')
            wanted = wanted.replace(before, after, 1)
        helper.require(wanted == current, 'Change is not exactly the two reviewed fixture corrections')
        old_tail, current_tail = controls.inline_test_tail(old), controls.inline_test_tail(current)
        helper.require(old_tail and current_tail and old[:old_tail[0]] == current[:current_tail[0]], 'Production prefix changed')
        helper.require(hashlib.sha256(current).hexdigest() == manifest['file_sha256'], 'Fixture file hash mismatch')
        report['fixture_only_proof'] = True
        print('FIXTURE_ONLY_PROOF', json.dumps({'source': source, 'tree': tree, 'parent': parent, 'baseline': baseline,
              'only_changed_file': path, 'production_prefix_unchanged': True,
              'all_other_tree_entries_unchanged': True, 'only_reviewed_fixture_changes': True}), flush=True)
        # These paths expand byte guards only. No unrelated selector or control runs.
        guard_cases = [{'path': item['path'], 'panic': {'test_path': item['test_path']}}
                       for item in manifest['guard_files']]
        checkout = controls.Checkout(root, source, tree, guard_cases)
        checkout.guard('initial')
        hashes = json.dumps(checkout.tests, sort_keys=True, indent=2) + '\n'
        digest = hashlib.sha256(hashes.encode('utf-8')).hexdigest()
        helper.require(len(checkout.tests) == manifest['test_hash_count'] and digest == manifest['test_hashes_sha256'], 'Complete test-byte manifest differs')
        (logs / 'test-hashes-before.json').write_text(hashes, encoding='utf-8')
        report['test_hashes'] = {'count': len(checkout.tests), 'sha256': digest}
        cases = controls.load_cases(manifest_path)
        helper.require(len(cases) == 2, 'Expected exactly two corrective test cases')

        def command(label, argv, case=None):
            needs_test = case is not None
            checkout.guard('before-' + label)
            result = helper.run_command(label, argv, needs_test, logs, source, tree, mode)
            checkout.guard('after-' + label)
            output = controls.ANSI.sub('', (logs / (label + '.log')).read_text(encoding='utf-8')).replace('\r\n', '\n')
            if needs_test:
                summaries = controls.SUMMARY.findall(output)
                outcomes = controls.OUTCOME.findall(output)
                exact = len(summaries) == 1 and summaries[0][:5] == ('ok', '1', '0', '0', '0') and outcomes == [(case['selector'], 'ok')]
                result.update({'exact_one_test_passed': exact, 'selector': case['selector'], 'summaries': summaries})
                result['passed'] = result['passed'] and exact
            result['passed'] = result['passed'] and not controls.COMPILER_ERROR.search(output)
            report['commands'].append(result)
            print('CORRECTIVE_COMMAND_RESULT', json.dumps(result), flush=True)
            helper.require(result['passed'], label + ' failed; no later control is credited')

        command('changed-file-rustfmt', ['rustfmt', '--edition', '2024', '--check', path])
        for case in cases:
            command('corrected-regression-' + case['name'], ['cargo', 'test', '--locked', '-p', case['crate'], '--lib', case['selector'], '--', '--exact'], case)
        helper.require({case['crate'] for case in cases} == {'craft-anything-ai'}, 'Expected only AI crate fixtures')
        command('ai-all-targets-clippy', ['cargo', 'clippy', '--locked', '-p', 'craft-anything-ai', '--all-targets', '--', '-D', 'warnings'])
        if mode == 'linux':
            for case in cases:
                changed_bytes = checkout.mutation(case)
                anchor = case['panic']['assertion_anchor'].encode('utf-8')
                helper.require(changed_bytes.count(anchor) == 1, 'Negative panic anchor is not unique')
                expected_line = changed_bytes[:changed_bytes.index(anchor)].count(b'\n') + 1
                try:
                    checkout.guard('before-negative-' + case['name'])
                    (root / case['path']).write_bytes(changed_bytes)
                    checkout.guard('mutated-negative-' + case['name'], (case['path'], changed_bytes))
                    negative = controls.test_invocation(case, True, checkout, logs, 1800)
                    negative['first_panic_at_expected_assertion'] = bool(negative.get('first_panic')) and negative['first_panic']['line'] == expected_line
                    negative['passed'] = negative['passed'] and negative['first_panic_at_expected_assertion']
                    report['negative'].append(negative)
                    checkout.guard('tested-negative-' + case['name'], (case['path'], changed_bytes))
                finally:
                    checkout.restore(case['path'])
                    checkout.guard('restored-negative-' + case['name'])
                # Prove restoration even when the mutation's outcome was wrong.
                report['restored_positive'].append(controls.test_invocation(case, False, checkout, logs, 1800))
                checkout.guard('after-restored-' + case['name'])
            helper.require(all(result['passed'] for result in report['negative'] + report['restored_positive']), 'Negative or restored-positive outcome failed')
        report['passed'] = True
    except BaseException as error:
        report.update({'passed': False, 'error': type(error).__name__ + ': ' + str(error)})
        print('CORRECTIVE_ERROR', report['error'], flush=True)
    finally:
        try:
            if checkout is not None:
                for path in checkout.originals:
                    checkout.restore(path)
                checkout.guard('final')
            helper.source_guard(source, tree, 'corrective-final')
            report['final_source_guard_passed'] = True
        except BaseException as error:
            report.update({'passed': False, 'final_source_guard_passed': False,
                           'final_guard_error': type(error).__name__ + ': ' + str(error)})
        (logs / 'corrective-summary.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
        print('CORRECTIVE_COMPLETE', json.dumps(report), flush=True)
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    sys.exit(main())
