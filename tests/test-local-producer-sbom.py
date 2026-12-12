"""Exercise the actual local-producer SBOM block without builds or host storage."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
IMAGES = ['localhost/mios-base:latest', 'localhost/mios-sys:latest', 'localhost/mios-cuda:latest',
          'localhost/mios-piper:latest', 'fixture-sunshine_image', 'fixture-node_image',
          'fixture-native_image', 'fixture-forge_image']
DIGEST = 'sha256:' + '1' * 64

class LocalProducerSbom(unittest.TestCase):
    def run_block(self, directory, image='', mode='valid', existing=True):
        source = (ROOT / 'usr/libexec/mios/57-mios-sys-build.sh').read_text()
        block = source.split('SBOM_DIR="${SBOM_DIR:-/usr/share/mios/artifacts/sbom}"', 1)[1].split('log "Pruning build-stage', 1)[0]
        native = directory / 'native'; native.mkdir(exist_ok=True)
        (native / 'manifest.json').write_text('{}')
        sbom = directory / 'sbom'; sbom.mkdir(exist_ok=True)
        path = sbom / 'bound-images.tsv'
        before = ('image\tdigest\tgroup\tsize_gb\n' +
                  ''.join(f'{ref}\tlocal\told\t{index}.5\n' for index, ref in enumerate(IMAGES)) +
                  f'{IMAGES[1]}\tstale\told\t99\n' +
                  'localhost/mios-sys\tlocal\tsys\t1.0\nlocalhost/mios-cuda\tlocal\tcuda\t1.0\n' +
                  'unrelated/image:tag\tkeep\textra\t9.0\n')
        if existing: path.write_text(before)
        pre = f'set -euo pipefail\nSBOM_DIR={sbom}\nCONF=fixture\n_native_dir={native}\n'
        for key in ['sunshine_image','node_image','native_image','forge_image','forge_ref','forge_commit','forge_base','forge_base_digest','forge_builder','forge_builder_digest','forge_patch_sha']:
            pre += f'_{key}=fixture-{key}\n'
        pre += f'bad_image={image!r}\nmode={mode!r}\n'
        pre += '''log() { printf '%s\\n' "$*"; }
_podman_local() {
 if [[ "$*" == *"$bad_image"* && -n "$bad_image" ]]; then
  case "$mode" in failed) return 1;; empty) return 0;; malformed) echo sha256:bad; return 0;; esac
 fi
 printf 'sha256:%064d\\n' 0 | tr 0 1
}
'''
        result = subprocess.run(['bash','-c',pre+block], capture_output=True, text=True, timeout=10)
        return result, path, before

    def test_every_failed_empty_or_malformed_image_refuses_before_any_sbom_write(self):
        for image in IMAGES:
            for mode in ['failed','empty','malformed']:
                with self.subTest(image=image,mode=mode), tempfile.TemporaryDirectory() as temporary:
                    directory = Path(temporary)
                    result, path, before = self.run_block(directory,image,mode)
                    self.assertNotEqual(result.returncode,0)
                    self.assertIn('no valid SHA-256 digest',result.stdout)
                    self.assertEqual(path.read_text(),before)
                    self.assertFalse((directory/'sbom/forge-build.json').exists())

    def test_valid_digests_replace_duplicates_preserve_sizes_and_aliases(self):
        with tempfile.TemporaryDirectory() as temporary:
            result, path, _ = self.run_block(Path(temporary))
            self.assertEqual(result.returncode,0,result.stderr)
            rows=[line.split('\t') for line in path.read_text().splitlines()[1:]]
            self.assertEqual(len(rows),11)
            for index,image in enumerate(IMAGES):
                matching=[r for r in rows if r[0]==image]
                self.assertEqual(len(matching),1)
                self.assertEqual(matching[0][1],DIGEST)
                self.assertEqual(matching[0][3],f'{index}.5')
            for alias in ['localhost/mios-sys','localhost/mios-cuda']:
                self.assertEqual(next(r for r in rows if r[0]==alias)[1],DIGEST)
            self.assertIn(['unrelated/image:tag','keep','extra','9.0'],rows)

    def test_missing_sbom_is_created_with_all_verified_outputs(self):
        with tempfile.TemporaryDirectory() as temporary:
            result,path,_=self.run_block(Path(temporary),existing=False)
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertEqual(path.read_text().splitlines()[0],'image\tdigest\tgroup\tsize_gb')
            self.assertEqual(len(path.read_text().splitlines()),11)

if __name__ == '__main__': unittest.main()
