// Puts the licence texts into the npm package before it is packed. npm leaves
// symbolic links out of a package, so these are copies, and git ignores them.
import { copyFileSync } from "node:fs";
import { resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
for (const name of ["LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.md"]) {
  copyFileSync(resolve(root, name), resolve(root, "packages/ts-sdk", name));
}
