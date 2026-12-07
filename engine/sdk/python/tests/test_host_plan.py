import json
import unittest
from dataclasses import replace

from fluentci.matrix import matrix, named, parallel
from fluentci.plan import Cache, Install, Provider, Task, Workspace


class HostPlanTests(unittest.TestCase):
    def test_matrix_preserves_host_options_on_the_wire(self):
        provider = Provider("macports", "rust", "/opt/bin/port")
        build = Task("build", "make", shared_resources=("db",),
                     package_environment=(provider,),
                     cache=Cache(("src",), ("out",), "make", ("Makefile",), True))
        tasks = matrix("build", (named("mac", None),), lambda _: build)
        install = Task("install", "", package_install=Install(Provider("homebrew"), ("jq",)))
        plan = parallel((install, *tasks), 2)
        configured = replace(plan, max_services=3, resource_dir=".locks",
                             workspace=Workspace(".", ("src",)))
        wire = json.loads(configured.to_json())
        self.assertEqual(wire["workspace"], {"source": ".", "inputs": ["src"]})
        self.assertEqual(wire["max_services"], 3)
        self.assertEqual(wire["resource_dir"], ".locks")
        installed, expanded = wire["tasks"]
        self.assertEqual(installed["package_install"], {
            "provider": {"manager": "homebrew", "backend": "native"}, "packages": ["jq"]})
        self.assertEqual(expanded["id"], "build[mac]")
        self.assertEqual(expanded["shared_resources"], ["db"])
        self.assertEqual(expanded["package_environment"], [
            {"manager": "macports", "backend": "rust", "executable": "/opt/bin/port"}])
        self.assertEqual(expanded["cache"], {"inputs": ["src"], "outputs": ["out"],
            "toolchain": "make", "toolchain_files": ["Makefile"], "relocatable": True})

    def test_inheriting_environment_is_opt_in(self):
        plan = parallel((Task("build", "make"),), 1)
        self.assertTrue(replace(plan, inherit_env=True).to_dict()["inherit_env"])
        wire = plan.to_dict()
        self.assertFalse(wire["inherit_env"])
        self.assertNotIn("workspace", wire)
        self.assertNotIn("shared_resources", wire["tasks"][0])
