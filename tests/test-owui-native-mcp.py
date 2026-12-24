#!/usr/bin/env python3
# AI-hint: The Settings page offers Open WebUI's provider API types and saves only the one chosen. What mios-owui-install-tools does with it is tested in its Rust module.
# AI-related: tests/settings_page.py, usr/share/mios/mios.toml [owui], src/mios-rs/mios-runtime/src/port/mios_owui_install_tools.rs
import unittest

from settings_page import fields, run_node


class ProviderTests(unittest.TestCase):
    def test_the_settings_page_offers_the_api_types_and_saves_only_that_value(self):
        field = fields("owui.api_type")["owui.api_type"]
        self.assertEqual((field["kind"], field["options"]), ("choice", ["responses", "chat_completions"]))
        initial = '[owui]\napi_type = "responses"\nmodel_id = "operator-model"\n\n[operator]\ncustom = "preserved"\n'
        for value in field["options"]:
            saved = run_node('out(toml.editToml(input.text, [{ path: ["owui", "api_type"], value: input.value }]));', {"text": initial, "value": value})
            self.assertEqual(saved, initial.replace('"responses"', f'"{value}"'))


if __name__ == "__main__":
    unittest.main()
