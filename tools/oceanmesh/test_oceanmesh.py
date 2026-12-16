import datetime as dt
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from tools.oceanmesh import oceanmesh


class TimeTests(unittest.TestCase):
    def test_iso_formats_explicit_utc_datetime(self):
        timestamp = dt.datetime(2024, 3, 1, 2, 3, 4, 567890, tzinfo=dt.timezone.utc)
        self.assertEqual(oceanmesh.iso(timestamp), "2024-03-01T02:03:04Z")

    def test_scan_days_crosses_utc_month_boundary(self):
        timestamp = dt.datetime(2024, 3, 1, tzinfo=dt.timezone.utc)
        with patch.object(oceanmesh, "now", return_value=timestamp):
            self.assertEqual(oceanmesh.scan_days(), ["20240301", "20240229"])


class ConfigAndTokenTests(unittest.TestCase):
    def setUp(self):
        temp_dir = tempfile.TemporaryDirectory()
        self.addCleanup(temp_dir.cleanup)
        self.directory = Path(temp_dir.name)
        env = patch.dict(os.environ, {}, clear=True)
        env.start()
        self.addCleanup(env.stop)

    def write_config(self, **config):
        path = self.directory / "config.json"
        path.write_text(json.dumps(config), encoding="utf-8")
        return str(path)

    def test_load_config_rejects_missing_file(self):
        path = self.directory / "missing.json"
        with self.assertRaisesRegex(oceanmesh.MeshError, "no config at"):
            oceanmesh.load_config(str(path))

    def test_load_config_requires_device_and_bedrock_url(self):
        required = {"device": "test-device", "bedrock_url": "https://bedrock.invalid"}
        for key in required:
            with self.subTest(missing=key):
                path = self.write_config(**{k: v for k, v in required.items() if k != key})
                with self.assertRaisesRegex(oceanmesh.MeshError, f'missing "{key}"'):
                    oceanmesh.load_config(path)

    def test_load_config_uses_env_path_and_fills_defaults(self):
        required = {"device": "test-device", "bedrock_url": "https://bedrock.invalid"}
        path = self.write_config(**required)
        with patch.dict(os.environ, {"OCEAN_MESH_CONFIG": path}):
            self.assertEqual(
                oceanmesh.load_config(),
                dict(required, root="/shared/mesh", poll_seconds=10, seats={}, _path=path),
            )

    def test_load_config_preserves_explicit_values(self):
        config = {
            "device": "test-device",
            "bedrock_url": "https://bedrock.invalid",
            "root": "/custom/mesh",
            "poll_seconds": 3,
            "seats": {"test-seat": {"url": "http://localhost:8080"}},
        }
        path = self.write_config(**config)
        self.assertEqual(oceanmesh.load_config(path), dict(config, _path=path))

    def test_read_token_prefers_env_value_over_env_file_over_config_file(self):
        env_file = self.directory / "env-token"
        env_file.write_text(" env-file-token\n", encoding="utf-8")
        config_file = self.directory / "config-token"
        config_file.write_text(" config-file-token\n", encoding="utf-8")
        config = {"token_file": str(config_file)}

        with patch.dict(os.environ, {"OCEAN_BEDROCK_TOKEN_FILE": str(env_file)}):
            with patch.dict(os.environ, {"OCEAN_BEDROCK_TOKEN": " \tdirect-token\n"}):
                self.assertEqual(oceanmesh.read_token(config), "direct-token")
            self.assertEqual(oceanmesh.read_token(config), "env-file-token")
        self.assertEqual(oceanmesh.read_token(config), "config-file-token")

    def test_read_token_rejects_missing_sources(self):
        with self.assertRaisesRegex(oceanmesh.MeshError, "no Bedrock token"):
            oceanmesh.read_token({})
