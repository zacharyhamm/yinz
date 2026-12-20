# Configuration preset goldens

These files contain the verbatim KDL strings returned by the Configuration
plugin at `9928a744990e38921a98ebe58c26e379a065319b`, when it was written in
Steel. The builtin mock host loaded `configuration.scm` with `is_setup_wizard`
set to `false` and called the exported Steel functions via `Runtime::invoke`.
The tests now compare them with `yinz_builtins::configuration_presets::generate`,
which replaced those functions.

| Fixture | Steel function | Primary | Secondary |
|---|---|---|---|
| `default-ctrl-alt.kdl` | `configuration-default-keybinds` | `"Ctrl"` | `"Alt"` |
| `default-no-primary.kdl` | `configuration-default-keybinds` | `""` | `"Alt"` |
| `default-no-secondary.kdl` | `configuration-default-keybinds` | `"Ctrl"` | `""` |
| `default-no-modifiers.kdl` | `configuration-default-keybinds` | `""` | `""` |
| `default-ctrl-ctrl.kdl` | `configuration-default-keybinds` | `"Ctrl"` | `"Ctrl"` |
| `default-ctrl-shift.kdl` | `configuration-default-keybinds` | `"Ctrl"` | `"Shift"` |
| `unlock-first-ctrl-alt.kdl` | `configuration-unlock-first-keybinds` | `"Ctrl"` | `"Alt"` |
| `unlock-first-no-modifiers.kdl` | `configuration-unlock-first-keybinds` | `""` | `""` |
| `unlock-first-ctrl-alt-shift.kdl` | `configuration-unlock-first-keybinds` | `"Ctrl"` | `"Alt Shift"` |
