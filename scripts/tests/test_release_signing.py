"""Keep release signing recoverable without rebuilding, using offline cosign stubs."""

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest
import zipfile

import yaml

ROOT = Path(__file__).resolve().parents[2]
MARKER_SPEC = importlib.util.spec_from_file_location(
    'release_marker', ROOT / 'scripts/verify_release_marker.py')
MARKER = importlib.util.module_from_spec(MARKER_SPEC)
MARKER_SPEC.loader.exec_module(MARKER)


class ReleaseSigningTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.workflow = yaml.load((ROOT / '.github/workflows/release.yml').read_text(),
                                 Loader=yaml.BaseLoader)
        cls.jobs = cls.workflow['jobs']
        cls.sign_step = next(step for step in cls.jobs['sign']['steps']
                             if step.get('name') == 'Sign and verify archive with retry')

    def action(self, job, action, *, name=None):
        return next(step for step in self.jobs[job]['steps']
                    if step.get('uses', '').startswith(f'actions/{action}@')
                    and (name is None or step.get('name') == name))

    def test_build_preserves_unsigned_outputs_without_cosign_or_oidc(self):
        build = self.jobs['build']
        self.assertNotIn('cosign', json.dumps(build))
        self.assertNotIn('id-token', build['permissions'])
        upload = self.action('build', 'upload-artifact', name='Preserve unsigned archives and checksums')
        guarded_upload = self.action('build', 'upload-artifact', name='Upload only the checked archives')
        check = next(step for step in build['steps']
                     if step.get('name') == 'Check the release archives before artifact upload')
        self.assertEqual(upload['with']['name'], 'unsigned-${{ matrix.artifact }}')
        self.assertEqual(upload['with']['if-no-files-found'], 'error')
        self.assertEqual(upload['with']['path'].splitlines(), [
            'duduclaw-*.tar.gz', 'duduclaw-*.zip', 'duduclaw-*.sha256'])
        self.assertEqual(guarded_upload['with'], {
            'name': upload['with']['name'],
            'path': 'checked-unsigned/*',
            'if-no-files-found': 'error',
        })
        self.assertEqual(upload['if'], "needs.delivery-gate.outputs.asset_guard_tag == ''")
        self.assertEqual(check['if'], "needs.delivery-gate.outputs.asset_guard_tag != ''")
        self.assertEqual(guarded_upload['if'], check['if'])
        self.assertEqual(build['steps'][-3:], [check, upload, guarded_upload])
        self.assertEqual([step['name'] for step in build['steps'][-5:-3]],
                         ['Package (macOS)', 'Package (Windows)'])

    def test_asset_guard_steps_use_the_verified_release_tag(self):
        key = 'DUDUCLAW_RELEASE_ASSET_TAG'
        callers = set()
        for job_id, job in self.jobs.items():
            job_tag = job.get('env', {}).get(key)
            for step in job.get('steps', []):
                script = step.get('run', '')
                if 'scripts/release_asset_guards.py' in script or './npm/scripts/publish.sh' in script:
                    callers.add(job_id)
                    with self.subTest(job=job_id, step=step.get('name')):
                        self.assertEqual(step.get('env', {}).get(key, job_tag),
                                         '${{ needs.delivery-gate.outputs.asset_guard_tag }}')
        self.assertLessEqual({'build', 'sign', 'release', 'npm-publish'}, callers)

    def test_sign_matrix_keeps_artifact_contract_and_publish_dependencies(self):
        sign = self.jobs['sign']
        self.assertEqual(sign['needs'], ['build', 'delivery-gate'])
        self.assertEqual(sign['permissions'], {'contents': 'read', 'id-token': 'write'})
        self.assertEqual(sign['strategy']['fail-fast'], 'false')
        builds = self.jobs['build']['strategy']['matrix']['include']
        self.assertEqual(sign['strategy']['matrix']['include'], [
            {'artifact': row['artifact'],
             'extension': 'zip' if row['os'] == 'windows-latest' else 'tar.gz',
             **({'app_bundle': 'true'} if row['os'] == 'macos-latest' else {})}
            for row in builds])
        self.assertEqual(self.action('sign', 'download-artifact')['with']['name'],
                         'unsigned-${{ matrix.artifact }}')
        upload = self.action('sign', 'upload-artifact', name='Upload verified signed archive')
        guarded_upload = self.action('sign', 'upload-artifact', name='Upload only the checked and signed archives')
        self.assertEqual(upload['with']['name'], '${{ matrix.artifact }}')
        self.assertEqual(upload['with']['overwrite'], 'true')
        self.assertEqual(upload['with']['if-no-files-found'], 'error')
        self.assertEqual(upload['with']['path'].splitlines(), [
            'duduclaw-*.tar.gz', 'duduclaw-*.zip', 'duduclaw-*.sha256',
            'duduclaw-*.sig', 'duduclaw-*.pem'])
        self.assertGreater(sign['steps'].index(upload), sign['steps'].index(self.sign_step))
        self.assertGreater(sign['steps'].index(guarded_upload), sign['steps'].index(self.sign_step))
        self.assertEqual(upload['if'], "needs.delivery-gate.outputs.asset_guard_tag == ''")
        self.assertEqual(guarded_upload['if'], "needs.delivery-gate.outputs.asset_guard_tag != ''")
        self.assertEqual(guarded_upload['with'], {
            'name': upload['with']['name'],
            'overwrite': 'true',
            'path': 'sign-inputs/checked/*',
            'if-no-files-found': 'error',
        })
        self.assertEqual(self.jobs['release']['needs'], ['sign', 'delivery-gate'])
        for job in ('release', 'npm-publish'):
            download = self.action(job, 'download-artifact')['with']
            self.assertEqual(download['pattern'], 'duduclaw-*')
            self.assertEqual(download['merge-multiple'], 'true')
        self.assertEqual(self.action('npm-publish', 'download-artifact')['with']['path'],
                         'artifacts')
        for job in ('npm-publish', 'pypi-publish'):
            self.assertIn('release', self.jobs[job]['needs'])
        self.assertEqual(self.jobs['pypi-publish']['permissions']['id-token'], 'write')
        self.assertNotIn('id-token', self.workflow['permissions'])

    def test_npm_only_preserves_gate_and_loads_only_the_workflow_script(self):
        recovery = "github.event_name == 'workflow_dispatch' && inputs.npm_only == true"
        dispatch = self.workflow['on']['workflow_dispatch']['inputs']['npm_only']
        self.assertEqual((dispatch['type'], dispatch['default']), ('boolean', 'false'))
        for job in ('build', 'sign', 'release', 'kb-model-bundles', 'pypi-publish'):
            self.assertEqual(self.jobs[job]['if'], '${{ !(' + recovery + ') }}')
        gate = self.jobs['delivery-gate']
        self.assertNotIn('if', gate)
        self.assertEqual(gate['with']['tag'], '${{ github.event.inputs.tag || github.ref_name }}')
        npm = self.jobs['npm-publish']
        self.assertEqual(npm['needs'], ['release', 'delivery-gate'])
        self.assertEqual(' '.join(npm['if'].split()),
                         "${{ !cancelled() && needs.delivery-gate.result == 'success' && "
                         "((" + recovery + ") || needs.release.result == 'success') }}")
        checkout = self.action('npm-publish', 'checkout')
        self.assertEqual(checkout['with']['ref'], '${{ needs.delivery-gate.outputs.commit }}')
        load = next(step for step in npm['steps'] if step.get('name', '').startswith('Load the npm recovery'))
        self.assertEqual(load['if'], recovery)
        self.assertEqual(load['env']['WORKFLOW_SHA'], '${{ github.sha }}')
        self.assertEqual(load['env']['REF_PROTECTED'], '${{ github.ref_protected }}')
        self.assertIn('[[ "$WORKFLOW_REF" == refs/heads/main && "$REF_PROTECTED" == true ]]', load['run'])
        self.assertIn('git fetch --no-tags --depth=1 origin "$WORKFLOW_SHA"', load['run'])
        self.assertEqual([line for line in load['run'].splitlines() if line.startswith('git checkout')],
                         ['git checkout "$WORKFLOW_SHA" -- npm/scripts/publish.sh'])
        download = next(step for step in npm['steps'] if step.get('name') == 'Download the published originals for npm')
        self.assertLess(npm['steps'].index(checkout), npm['steps'].index(load))
        self.assertLess(npm['steps'].index(load), npm['steps'].index(download))
        self.assertIn('gh release download "$DUDUCLAW_RELEASE_ASSET_TAG"', download['run'])
        self.assertNotIn('DUDUCLAW_RELEASE_ASSET_TAG', self.jobs['build']['env'])

    def release_archive(self, root, name, version):
        path = root / name
        payload = MARKER.HEADER + version.encode('ascii') + MARKER.SUFFIX
        if name.endswith('.zip'):
            executable = ('DuDuClaw Gateway.app/Contents/MacOS/duduclaw'
                          if name.endswith('.app.zip') else 'duduclaw.exe')
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr(executable, payload)
        else:
            with tarfile.open(path, 'w:gz') as archive:
                entry = tarfile.TarInfo('duduclaw')
                entry.size = len(payload)
                archive.addfile(entry, io.BytesIO(payload))
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        root.joinpath(name + '.sha256').write_text(f'{digest}  {name}\n')

    def run_signing(self, sign_failures=0, verify_failures=0, checksum_failure=0,
                    *, guarded=False, app_bundle=False, version='1.89.0'):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = 'duduclaw-darwin-arm64.tar.gz' if app_bundle else 'duduclaw-windows-x64.zip'
            app_zip = 'duduclaw-darwin-arm64.app.zip'
            self.release_archive(root, archive, version)
            if app_bundle:
                self.release_archive(root, app_zip, version)
            (root / 'scripts').symlink_to(ROOT / 'scripts', target_is_directory=True)
            stubs = {
                'cosign': '''#!/bin/bash
set -eu
command=$1
count_file="$PWD/$command.count"
count=0
if [ -f "$count_file" ]; then count=$(cat "$count_file"); fi
count=$((count + 1))
echo "$count" > "$count_file"
printf '%s\\n' "$*" >> calls
case "$command" in
  sign-blob) failures=$SIGN_FAILURES ;;
  verify-blob) failures=$VERIFY_FAILURES ;;
  *) exit 99 ;;
esac
[ "$count" -gt "$failures" ] || exit 1
if [ "$command" = sign-blob ]; then
  while [ "$#" -gt 1 ]; do shift; done
  printf '%s\n' "fixture signature" > "$1.sig"
  printf '%s\n' "fixture certificate" > "$1.pem"
fi
''',
                'sleep': '#!/bin/bash\necho "$1" >> delays\n',
                'sha256sum': '#!/bin/bash\nexit "$CHECKSUM_FAILURE"\n',
            }
            for name, source in stubs.items():
                path = root / name
                path.write_text(source)
                path.chmod(0o755)
            result = subprocess.run(['bash', '-c', self.sign_step['run']], cwd=root,
                                    env={**os.environ, 'PATH': f'{root}:{os.environ["PATH"]}',
                                         'ARCHIVE': archive,
                                         'APP_ZIP': app_zip,
                                         'APP_BUNDLE': 'true' if app_bundle else 'false',
                                         'DUDUCLAW_RELEASE_ASSET_TAG': 'v1.89.0' if guarded else '',
                                         'GITHUB_WORKSPACE': str(ROOT),
                                         'CERTIFICATE_IDENTITY': 'https://github.com/repo/workflow@ref',
                                         'SIGN_FAILURES': str(sign_failures),
                                         'VERIFY_FAILURES': str(verify_failures),
                                         'CHECKSUM_FAILURE': str(checksum_failure)},
                                    text=True, capture_output=True, timeout=10)
            def lines(name):
                path = root / name
                return path.read_text().splitlines() if path.exists() else []
            checked = root / 'checked'
            outputs = sorted(path.name for path in checked.iterdir()) if checked.exists() else []
            return result, lines('calls'), lines('delays'), outputs

    def test_transient_sign_and_verify_errors_retry_independently(self):
        result, calls, delays, _ = self.run_signing(sign_failures=2, verify_failures=1)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(delays, ['30', '60', '30'])
        self.assertEqual(sum(c.startswith('sign-blob ') for c in calls), 3)
        self.assertEqual(sum(c.startswith('verify-blob ') for c in calls), 2)
        self.assertIn('--yes --output-signature duduclaw-windows-x64.zip.sig '
                      '--output-certificate duduclaw-windows-x64.zip.pem', calls[0])
        self.assertIn('--certificate-identity https://github.com/repo/workflow@ref', calls[-1])
        self.assertIn('--certificate-oidc-issuer https://token.actions.githubusercontent.com',
                      calls[-1])
        self.assertIn('--signature duduclaw-windows-x64.zip.sig', calls[-1])
        self.assertIn('--certificate duduclaw-windows-x64.zip.pem', calls[-1])
        self.assertEqual(self.sign_step['env']['CERTIFICATE_IDENTITY'],
                         'https://github.com/${{ github.workflow_ref }}')

    def test_exhausted_sign_or_verify_fails_closed_with_bounded_backoff(self):
        for sign_failures, verify_failures, expected_calls in ((6, 0, 6), (0, 6, 7)):
            with self.subTest(sign_failures=sign_failures):
                result, calls, delays, outputs = self.run_signing(sign_failures, verify_failures)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(len(calls), expected_calls)
                self.assertEqual(delays, ['30', '60', '120', '240', '480'])
                self.assertIn('failed after 6 attempts', result.stdout)
                self.assertEqual(outputs, [])

    def test_checksum_failure_prevents_signing(self):
        result, calls, delays, outputs = self.run_signing(checksum_failure=1)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [])
        self.assertEqual(delays, [])
        self.assertEqual(outputs, [])

    def test_guarded_signing_verifies_and_stages_both_mac_archives(self):
        result, calls, delays, outputs = self.run_signing(guarded=True, app_bundle=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        archives = ['duduclaw-darwin-arm64.tar.gz', 'duduclaw-darwin-arm64.app.zip']
        self.assertEqual([call.split()[-1] for call in calls],
                         [archive for archive in archives for _ in range(2)])
        self.assertEqual([call.split()[0] for call in calls], ['sign-blob', 'verify-blob'] * 2)
        self.assertEqual(delays, [])
        self.assertEqual(outputs, sorted(
            archive + suffix for archive in archives for suffix in ('', '.sha256', '.sig', '.pem')))

    def test_guarded_signing_rejects_the_wrong_build_version(self):
        result, calls, delays, outputs = self.run_signing(guarded=True, version='1.88.0')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('binary marker does not match release tag', result.stderr)
        self.assertEqual((calls, delays, outputs), ([], [], []))


if __name__ == '__main__':
    unittest.main()
