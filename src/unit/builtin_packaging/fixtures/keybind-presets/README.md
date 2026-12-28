# Configuration preset goldens

These fixtures preserve the Steel configuration plugin's KDL at
`9928a744990e38921a98ebe58c26e379a065319b`. The mock host loaded
`configuration.scm` with `is_setup_wizard=false` and called
`configuration-default-keybinds` or `configuration-unlock-first-keybinds`.

[`preset_goldens_match`](../../configuration_presets.rs) lists each modifier
pair and compares the Rust generator's output byte for byte.
