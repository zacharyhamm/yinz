import { dirname, join } from "node:path";
import { parse } from "npm:yaml@2.9.1";
import { z } from "npm:zod@4.6.7";

const root = dirname(import.meta.dirname!);
const files = z.array(z.string().min(1)).default([]);
const Manifest = z.object({
  models: files,
  behaviors: files,
  reports: files,
  include: files,
  workflows: files,
});

// Type-check with only the declared files. A normal in-tree check can resolve
// an import that will be missing from the installed extension.
for (const file of Deno.readDirSync(root)) {
  if (!file.name.endsWith(".yaml")) continue;
  Deno.test(`${file.name} ships its entry points and their imports`, async () => {
    const manifest = Manifest.parse(
      parse(await Deno.readTextFile(join(root, file.name))),
    );
    const stage = await Deno.makeTempDir();
    try {
      const modules: string[] = [];
      const kind = manifest.models.length ? "models" : "behaviors";
      for (
        const [dir, entries] of [
          [kind, [...manifest[kind], ...manifest.include]],
          ["reports", manifest.reports],
        ] as const
      ) {
        for (const entry of entries) {
          if (entry.split("/").includes("..")) throw new Error(entry);
          const path = join(stage, dir, entry);
          await Deno.mkdir(dirname(path), { recursive: true });
          await Deno.copyFile(join(root, dir, entry), path);
          modules.push(path);
        }
      }
      for (const name of manifest.workflows) {
        await Deno.stat(join(root, "../workflows", name));
      }
      if (!modules.length) throw new Error("missing extension entry points");
      const result = await new Deno.Command(Deno.execPath(), {
        cwd: root,
        args: ["check", "--frozen", ...modules],
      }).output();
      if (!result.success) {
        throw new Error(new TextDecoder().decode(result.stderr));
      }
    } finally {
      await Deno.remove(stage, { recursive: true });
    }
  });
}
