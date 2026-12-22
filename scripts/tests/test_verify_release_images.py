"""Regressions for release-time, by-digest GHCR readback."""

import copy
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "verify_release_images.py"
SPEC = importlib.util.spec_from_file_location("verify_release_images", SCRIPT)
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)

IMAGE = VERIFY.IMAGES[0]
TAG = "v1.89.0"
REVISION = "a" * 40
AMD64 = "sha256:" + "1" * 64
ARM64 = "sha256:" + "2" * 64
ATTESTATION = "sha256:" + "3" * 64
INDEX = {
    "schemaVersion": 2,
    "mediaType": "application/vnd.oci.image.index.v1+json",
    "manifests": [
        {"digest": AMD64, "mediaType": "application/vnd.oci.image.manifest.v1+json",
         "platform": {"os": "linux", "architecture": "amd64"}},
        {"digest": ARM64, "mediaType": "application/vnd.oci.image.manifest.v1+json",
         "platform": {"os": "linux", "architecture": "arm64"}},
        {"digest": ATTESTATION, "mediaType": "application/vnd.oci.image.manifest.v1+json",
         "platform": {"os": "unknown", "architecture": "unknown"},
         "annotations": {"vnd.docker.reference.type": "attestation-manifest",
                         "vnd.docker.reference.digest": AMD64}},
    ],
}


class ReleaseImageReadbackTests(unittest.TestCase):
    def config(self, arch, revision=REVISION):
        return {"os": "linux", "architecture": arch, "config": {"Labels": {VERIFY.SOURCE: revision}}}

    def test_uses_architecture_digests_and_ignores_attestations(self):
        response = [INDEX, self.config("amd64"), self.config("arm64"), INDEX]
        with patch.object(VERIFY, "inspect", side_effect=response) as inspect, patch("builtins.print"):
            VERIFY.verify_image(IMAGE, TAG, REVISION)
        self.assertEqual([call.args[0] for call in inspect.call_args_list],
                         [f"{IMAGE}:{TAG}", f"{IMAGE}@{AMD64}", f"{IMAGE}@{ARM64}", f"{IMAGE}:{TAG}"])

    def test_index_must_contain_both_distinct_platforms(self):
        for manifests in [INDEX["manifests"][:1],
                          [*INDEX["manifests"], INDEX["manifests"][0]],
                          [INDEX["manifests"][0], dict(INDEX["manifests"][1], digest=AMD64)]]:
            with self.subTest(manifests=manifests), self.assertRaises(ValueError):
                VERIFY.verify_index(dict(INDEX, manifests=manifests))

    def test_attestation_must_refer_to_a_published_platform(self):
        index = copy.deepcopy(INDEX)
        index["manifests"][2]["annotations"]["vnd.docker.reference.digest"] = ATTESTATION
        with self.assertRaisesRegex(ValueError, "attestation"):
            VERIFY.verify_index(index)

    def test_wrong_image_arch_or_source_revision_is_rejected(self):
        for config in [self.config("arm64"), self.config("amd64", "b" * 40), self.config("amd64", "")]:
            with self.subTest(config=config), patch.object(VERIFY, "inspect", side_effect=[INDEX, config]):
                with self.assertRaises(ValueError):
                    VERIFY.verify_image(IMAGE, TAG, REVISION)

    def test_changed_versioned_tag_is_rejected(self):
        changed = copy.deepcopy(INDEX)
        changed["manifests"][1]["digest"] = "sha256:" + "4" * 64
        with patch.object(VERIFY, "inspect", side_effect=[INDEX, self.config("amd64"), self.config("arm64"), changed]):
            with self.assertRaisesRegex(ValueError, "tag changed"):
                VERIFY.verify_image(IMAGE, TAG, REVISION)
