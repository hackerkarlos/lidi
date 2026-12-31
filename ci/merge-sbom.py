"""One CycloneDX SBOM for a release, of the SBOMs that cargo-cyclonedx writes per package.

usage: python3 -I merge-sbom.py <version> <sbom.json>... >merged.json

The package of each SBOM becomes a component of "lidi"; a crate that several of them use is
listed once, with everything any of them makes it depend on.
"""

import json
import sys


def merge(version, boms):
    root = {"type": "application", "bom-ref": f"lidi@{version}", "name": "lidi", "version": version}
    components = {}
    depends = {root["bom-ref"]: set()}
    for bom in boms:
        package = bom["metadata"]["component"]
        depends[root["bom-ref"]].add(package["bom-ref"])
        for component in [package, *bom["components"]]:
            components.setdefault(component["bom-ref"], component)
        for entry in bom["dependencies"]:
            depends.setdefault(entry["ref"], set()).update(entry.get("dependsOn", []))
    first = boms[0]
    return {
        "bomFormat": "CycloneDX",
        "specVersion": first["specVersion"],
        "serialNumber": first["serialNumber"],
        "version": 1,
        "metadata": {**first["metadata"], "component": root},
        "components": [components[ref] for ref in sorted(components)],
        "dependencies": [
            {"ref": ref, "dependsOn": sorted(on)} for ref, on in sorted(depends.items())
        ],
    }


def main():
    version, *paths = sys.argv[1:]
    boms = []
    for path in paths:
        with open(path, encoding="utf-8") as file:
            boms.append(json.load(file))
    json.dump(merge(version, boms), sys.stdout, indent=2)


if __name__ == "__main__":
    main()
