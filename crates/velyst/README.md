<p align="center">
  <img src="https://raw.githubusercontent.com/voxell-tech/velyst/main/.github/assets/velyst-logo.svg" alt="Velyst" width="160">
</p>

# Velyst

[![License](https://img.shields.io/badge/license-MIT%2FApache-blue.svg)](https://github.com/voxell-tech/velyst#license)
[![Crates.io](https://img.shields.io/crates/v/velyst.svg)](https://crates.io/crates/velyst)
[![Downloads](https://img.shields.io/crates/d/velyst.svg)](https://crates.io/crates/velyst)
[![Docs](https://docs.rs/velyst/badge.svg)](https://docs.rs/velyst/latest/velyst/)
[![CI](https://github.com/voxell-tech/velyst/workflows/CI/badge.svg)](https://github.com/voxell-tech/velyst/actions)
[![Discord](https://img.shields.io/discord/442334985471655946.svg?label=&logo=discord&logoColor=ffffff&color=7389D8&labelColor=6A7EC2)](https://discord.gg/Mhnyp6VYEQ)

Interactive [Typst](https://typst.app) content creator using [Vello](https://github.com/linebender/vello) and [Bevy](https://bevyengine.org).

<https://github.com/user-attachments/assets/623bb109-59cf-468f-a341-da3a60b5c275>

## Quickstart

Velyst renders Typst content using Typst functions.
This example shows you how to render a simple white box in the center of the screen.
To get started rendering a simple box, create a function inside a `.typ` file:

```typ
#let main() = {
  place(center + horizon)[
    #box(width: 10em, height: 10em, fill: white)
  ]
}
```

Then, in your `.rs` file, load your Typst asset file and register your function.

```rust no_run
use bevy::prelude::*;
use bevy_vello::prelude::*;
use velyst::prelude::*;

fn main() {
    App::new()
        .add_plugins((
            DefaultPlugins,
            bevy_vello::VelloPlugin::default(),
            velyst::VelystPlugin,
        ))
        .register_typst_func::<MainFunc>()
        .add_systems(Startup, setup)
        .run();
}

fn setup(mut commands: Commands, asset_server: Res<AssetServer>) {
    commands.spawn((Camera2d, VelloView));

    commands.spawn((
        VelystFunc::new(
            asset_server.load("typst/box.typ"),
            MainFunc::default(),
        ),
        WorldScene::default(),
    ));
}

typst_func!(
    "main",
    #[derive(Default)]
    struct MainFunc {},
);
```

*Associated example [here](https://github.com/voxell-tech/velyst/blob/main/examples/velyst_demo/examples/center_box.rs)!*

## Asynchronous compilation

Velyst evaluates sources and lays out content on Bevy's async compute
task pool, so a slow compile does not block the frame. Results appear
one or more frames later. To compile synchronously instead:

```rust,ignore
app.insert_resource(VelystCompile::Synchronous);
```

## Whole documents

`VelystDocument<T>` compiles a whole Typst document on an entity: a main
source, files served ahead of the world's, and optionally a
`FileResolver` for files the world does not have. Each compile runs on
the async compute task pool, one per entity at a time; a document
changed while its entity compiles is compiled next, skipping the
versions in between. `T` post-processes the compile on the task's
thread and returns the component inserted on the entity.

```rust no_run
use bevy::prelude::*;
use velyst::prelude::*;

#[derive(Clone)]
struct PageCount;

#[derive(Component)]
struct Pages(usize);

impl ProcessDocument for PageCount {
    type Output = Pages;

    fn process(
        self,
        _: &TypstDocument,
        compiled: Compiled<PagedDocument>,
    ) -> Pages {
        Pages(compiled.output.map_or(0, |document| document.pages().len()))
    }
}

App::new().add_plugins((
    DefaultPlugins,
    velyst::VelystPlugin,
    VelystDocumentPlugin::<PageCount>::default(),
));
```

*Associated example [here](https://github.com/voxell-tech/velyst/blob/main/examples/velyst_demo/examples/document.rs)!*

## Interactions

Velyst is also compatible with `bevy_ui` interactions.

![game ui](./.github/assets/game_ui.png)

*Associated example [here](https://github.com/voxell-tech/velyst/blob/main/examples/velyst_demo/examples/game_ui.rs)!*

## Join the community!

You can join us on the [Voxell discord server](https://discord.gg/Mhnyp6VYEQ).

## License

`velyst` is dual-licensed under either:

- MIT License ([LICENSE-MIT](LICENSE-MIT) or [http://opensource.org/licenses/MIT](http://opensource.org/licenses/MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or [http://www.apache.org/licenses/LICENSE-2.0](http://www.apache.org/licenses/LICENSE-2.0))

This means you can select the license you prefer!
This dual-licensing approach is the de-facto standard in the Rust ecosystem and there are [very good reasons](https://github.com/bevyengine/bevy/issues/2373) to include both.
