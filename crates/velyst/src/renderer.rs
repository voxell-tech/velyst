use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy::ui::ContentSize;
use bevy_vello::prelude::*;
use imaging::filter::FilterEffectsRef;
use imaging::record::Glyph;
use imaging::{
    BlurredRoundedRect, ClipRef, ContextRef, FillRef, GlyphRunRef,
    GroupRef, PaintSink, StrokeRef,
};
use imaging_vello::vello;
use imaging_vello::{VelloScene, VelloSceneSink};
use kanva::prelude::*;
use typst::foundations::Content;
use typst::layout::{Abs, Axes, Frame, Region, Size};
use vello::Scene;
use vello::peniko::kurbo::{Affine, Rect};

use crate::func::VelystContent;
use crate::{VelystCompile, VelystSet};
use velyst_world::{OwnedTypstWorld, VelystWorld};

pub struct VelystRendererPlugin;

impl Plugin for VelystRendererPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VelystCompile>().add_systems(
            PostUpdate,
            (
                (
                    (apply_ui_layouts, apply_world_layouts),
                    (layout_ui_content, layout_world_content),
                    comemo_evict,
                    build_kanva_scene,
                )
                    .chain()
                    .in_set(VelystSet::Layout),
                (
                    render_ui_scene,
                    render_world_scene,
                    update_world_bounds,
                    render_ui_kanva,
                    render_world_kanva,
                )
                    .in_set(VelystSet::Render),
            ),
        );
    }
}

/// Layout [`VelystContent`] into a [`VelystFrame`] in UI coordinates.
fn layout_ui_content(
    world: VelystWorld,
    compile: Res<VelystCompile>,
    mut q_contents: Query<
        (
            &VelystContent,
            &mut LayoutTask,
            &mut VelystFrame,
            &Visibility,
            &Node,
            &ComputedNode,
            &mut ContentSize,
            &ComputedUiRenderTargetInfo,
        ),
        (
            Or<(
                Changed<VelystContent>,
                Changed<Visibility>,
                Changed<ComputedNode>,
            )>,
            With<UiScene>,
        ),
    >,
) {
    for (
        content,
        mut task,
        mut scene,
        viz,
        node,
        computed_node,
        mut content_size,
        target_info,
    ) in q_contents.iter_mut()
    {
        let scale_factor = target_info.scale_factor();
        if scale_factor == 0.0 {
            continue;
        }

        if viz == Visibility::Hidden {
            continue;
        }

        let mut size = Size::splat(Abs::inf());

        if node.width != Val::Auto {
            size.x =
                Abs::pt((computed_node.size.x / scale_factor) as f64);
        }
        if node.height != Val::Auto {
            size.y =
                Abs::pt((computed_node.size.y / scale_factor) as f64);
        }

        let region = Region::new(size, Axes::splat(false));
        if let Some(frame) =
            task.lay_out(&world, *compile, &content.0, region)
        {
            apply_ui_frame(
                frame,
                scale_factor,
                &mut scene,
                &mut content_size,
            );
        }
    }
}

/// Applies the results of finished UI layout tasks.
fn apply_ui_layouts(
    world: VelystWorld,
    mut q_tasks: Query<
        (
            &mut LayoutTask,
            &mut VelystFrame,
            &mut ContentSize,
            &ComputedUiRenderTargetInfo,
        ),
        With<UiScene>,
    >,
) {
    for (mut task, mut scene, mut content_size, target_info) in
        q_tasks.iter_mut()
    {
        if let Some(frame) = task.poll(&world) {
            apply_ui_frame(
                frame,
                target_info.scale_factor(),
                &mut scene,
                &mut content_size,
            );
        }
    }
}

fn apply_ui_frame(
    frame: Frame,
    scale_factor: f32,
    scene: &mut VelystFrame,
    content_size: &mut ContentSize,
) {
    let frame_size = frame.size();
    let size = Vec2::new(
        frame_size.x.to_pt() as f32,
        frame_size.y.to_pt() as f32,
    ) * scale_factor;
    *content_size = ContentSize::fixed_size(size);
    scene.0 = Some(frame);
}

/// Layout [`VelystContent`] into a [`VelystFrame`] in world
/// coordinates.
fn layout_world_content(
    world: VelystWorld,
    compile: Res<VelystCompile>,
    mut q_contents: Query<
        (
            &VelystContent,
            &mut LayoutTask,
            &mut VelystFrame,
            &WorldScene,
            &Visibility,
        ),
        (
            Or<(
                Changed<VelystContent>,
                Changed<Visibility>,
                Changed<WorldScene>,
            )>,
            With<WorldScene>,
        ),
    >,
) {
    for (content, mut task, mut scene, world_scene, viz) in
        q_contents.iter_mut()
    {
        if viz == Visibility::Hidden {
            continue;
        }

        let mut size = Size::splat(Abs::inf());

        if let Some(width) = world_scene.width {
            size.x = Abs::pt(width);
        }
        if let Some(height) = world_scene.height {
            size.y = Abs::pt(height);
        }

        let region = Region::new(size, Axes::splat(false));
        if let Some(frame) =
            task.lay_out(&world, *compile, &content.0, region)
        {
            scene.0 = Some(frame);
        }
    }
}

/// Applies the results of finished world layout tasks.
fn apply_world_layouts(
    world: VelystWorld,
    mut q_tasks: Query<
        (&mut LayoutTask, &mut VelystFrame),
        With<WorldScene>,
    >,
) {
    for (mut task, mut scene) in q_tasks.iter_mut() {
        if let Some(frame) = task.poll(&world) {
            scene.0 = Some(frame);
        }
    }
}

/// Sets each world scene's [`Aabb`] to the bounds of its frame, so
/// Bevy culls the scene by the page instead of the default empty
/// bounds `bevy_vello` inserts. Skips entities with [`NoAutoAabb`].
fn update_world_bounds(
    mut q_scenes: Query<
        (&VelystFrame, &WorldScene, &mut Aabb),
        (
            Or<(
                Changed<VelystFrame>,
                Changed<WorldScene>,
                Added<Aabb>,
            )>,
            Without<NoAutoAabb>,
        ),
    >,
) {
    for (scene, world_scene, mut aabb) in q_scenes.iter_mut() {
        let Some(frame) = &scene.0 else { continue };
        *aabb = frame_aabb(frame, world_scene.anchor);
    }
}

/// The bounds of `frame` drawn at `anchor`.
fn frame_aabb(frame: &Frame, anchor: Vec2) -> Aabb {
    let frame_size = frame.size();
    let width = frame_size.x.to_pt() as f32;
    let height = frame_size.y.to_pt() as f32;

    // Bevy_vello flips Y when rendering world scenes, so the
    // scene occupies [0, width] × [0, -height] in
    // local space. Anchor shifts the origin
    // within that rect (normalized 0..1).
    let center = Vec3A::new(
        width * (0.5 - anchor.x),
        height * (anchor.y - 0.5),
        0.0,
    );
    let half_extents = Vec3A::new(width / 2.0, height / 2.0, 0.0);
    Aabb {
        center,
        half_extents,
    }
}

/// An entity's in-flight layout task, and the latest layout requested
/// while it runs, which is spawned when the task completes. Queueing
/// instead of restarting lets content that changes every frame still
/// be displayed.
#[derive(Component, Default)]
struct LayoutTask {
    running: Option<Task<Option<Frame>>>,
    next: Option<(Content, Region)>,
}

impl LayoutTask {
    /// Lays out `content` in `region` synchronously and returns the
    /// frame, or spawns a layout task.
    fn lay_out(
        &mut self,
        world: &VelystWorld,
        compile: VelystCompile,
        content: &Content,
        region: Region,
    ) -> Option<Frame> {
        match compile {
            VelystCompile::Synchronous => {
                // An in-flight task's result would be stale.
                *self = Self::default();
                world.layout_frame(content, region)
            }
            VelystCompile::Asynchronous => {
                if self.running.is_some() {
                    self.next = Some((content.clone(), region));
                } else {
                    self.running = Some(spawn_layout(
                        world.to_owned_world(),
                        content.clone(),
                        region,
                    ));
                }
                None
            }
        }
    }

    /// The frame of a task completed since the last call. Spawns the
    /// queued layout, if any.
    fn poll(&mut self, world: &VelystWorld) -> Option<Frame> {
        let frame = check_ready(self.running.as_mut()?)?;
        self.running = self.next.take().map(|(content, region)| {
            spawn_layout(world.to_owned_world(), content, region)
        });
        frame
    }
}

fn spawn_layout(
    world: OwnedTypstWorld,
    content: Content,
    region: Region,
) -> Task<Option<Frame>> {
    AsyncComputeTaskPool::get().spawn(async move {
        world.as_world().layout_frame(&content, region)
    })
}

/// Clear cache regularly to prevent memory build ups.
fn comemo_evict() {
    typst::comemo::evict(4);
}

/// Render [`VelystFrame`] into a [`UiVelloScene`].
fn render_ui_scene(
    mut q_scenes: Query<
        (&VelystFrame, &mut UiVelloScene, &Visibility),
        (
            Or<(Changed<VelystFrame>, Changed<Visibility>)>,
            With<UiScene>,
            Without<VelystKanva>,
        ),
    >,
) {
    for (scene, mut vello_scene, viz) in q_scenes.iter_mut() {
        if viz == Visibility::Hidden {
            continue;
        }
        let Some(frame) = &scene.0 else { continue };
        *vello_scene =
            UiVelloScene::from(frame_to_scene(frame, Vec2::ZERO));
    }
}

/// Render [`VelystFrame`] into a [`VelloScene2d`].
fn render_world_scene(
    mut q_scenes: Query<
        (&VelystFrame, &WorldScene, &mut VelloScene2d, &Visibility),
        (
            Or<(
                Changed<VelystFrame>,
                Changed<Visibility>,
                Changed<WorldScene>,
            )>,
            With<WorldScene>,
            Without<VelystKanva>,
        ),
    >,
) {
    for (scene, world_scene, mut vello_scene, viz) in
        q_scenes.iter_mut()
    {
        if viz == Visibility::Hidden {
            continue;
        }
        let Some(frame) = &scene.0 else { continue };
        *vello_scene = VelloScene2d::from(frame_to_scene(
            frame,
            world_scene.anchor,
        ));
    }
}

/// Build a [`VelystKanva`] from the laid-out [`VelystFrame`] frame.
fn build_kanva_scene(
    mut q_scenes: Query<
        (&VelystFrame, &mut VelystKanva),
        Changed<VelystFrame>,
    >,
) {
    for (scene, mut kanva) in q_scenes.iter_mut() {
        let Some(frame) = &scene.0 else { continue };
        let mut builder = KanvaBuilder::new();
        kanva_typst::render_frame(frame, &mut builder);
        kanva.0 = builder.build();
    }
}

/// Render [`VelystKanva`] into a [`UiVelloScene`].
fn render_ui_kanva(
    mut q_scenes: Query<
        (&VelystKanva, &VelystFrame, &mut UiVelloScene, &Visibility),
        (
            Or<(Changed<VelystKanva>, Changed<Visibility>)>,
            With<UiScene>,
        ),
    >,
) {
    for (kanva, scene, mut vello_scene, viz) in q_scenes.iter_mut() {
        if viz == Visibility::Hidden {
            continue;
        }
        let Some(frame) = &scene.0 else { continue };
        *vello_scene = UiVelloScene::from(kanva_to_scene(
            &kanva.0,
            frame,
            Vec2::ZERO,
        ));
    }
}

/// Render [`VelystKanva`] into a [`VelloScene2d`].
fn render_world_kanva(
    mut q_scenes: Query<
        (
            &VelystKanva,
            &VelystFrame,
            &WorldScene,
            &mut VelloScene2d,
            &Visibility,
        ),
        (
            Or<(
                Changed<VelystKanva>,
                Changed<Visibility>,
                Changed<WorldScene>,
            )>,
            With<WorldScene>,
        ),
    >,
) {
    for (kanva, scene, world_scene, mut vello_scene, viz) in
        q_scenes.iter_mut()
    {
        if viz == Visibility::Hidden {
            continue;
        }
        let Some(frame) = &scene.0 else { continue };
        *vello_scene = VelloScene2d::from(kanva_to_scene(
            &kanva.0,
            frame,
            world_scene.anchor,
        ));
    }
}

fn kanva_to_scene(
    kanva: &Kanva,
    frame: &Frame,
    anchor: Vec2,
) -> Scene {
    let frame_size = frame.size();
    let w = frame_size.x.to_pt();
    let h = frame_size.y.to_pt();

    let surface_clip = Rect::new(0.0, 0.0, w, h);

    let mut inner = VelloScene::new();
    let mut sink = VelloSceneSink::new(&mut inner, surface_clip);
    kanva.render(&mut sink);
    if let Err(err) = sink.finish() {
        warn!("Kanva content could not be drawn: {err}");
    }

    let mut scene = Scene::new();
    scene.append(
        inner.native(),
        Some(Affine::translate((
            -w * anchor.x as f64,
            -h * anchor.y as f64,
        ))),
    );
    scene
}

fn frame_to_scene(frame: &Frame, anchor: Vec2) -> Scene {
    let frame_size = frame.size();
    let w = frame_size.x.to_pt();
    let h = frame_size.y.to_pt();

    let surface_clip = Rect::new(0.0, 0.0, w, h);

    let mut inner = VelloScene::new();
    let mut sink = VelloSceneSink::new(&mut inner, surface_clip);
    typst_imaging::render_frame(frame, &mut Unfiltered(&mut sink));
    if let Err(err) = sink.finish() {
        warn!("Typst frame could not be drawn: {err}");
    }

    let mut scene = Scene::new();
    scene.append(
        inner.native(),
        Some(Affine::translate((
            -w * anchor.x as f64,
            -h * anchor.y as f64,
        ))),
    );
    scene
}

/// Forwards to the inner sink with every group's filters removed.
///
/// SVG images in a Typst frame can carry filters (such as a Gaussian
/// blur), which [`VelloSceneSink`] rejects by discarding the whole
/// recording. Dropping them draws the filtered content unfiltered and
/// keeps the rest of the frame.
struct Unfiltered<S>(S);

impl<S: PaintSink> PaintSink for Unfiltered<S> {
    fn push_context(&mut self, context: ContextRef<'_>) {
        self.0.push_context(context);
    }

    fn pop_context(&mut self) {
        self.0.pop_context();
    }

    fn push_clip(&mut self, clip: ClipRef<'_>) {
        self.0.push_clip(clip);
    }

    fn pop_clip(&mut self) {
        self.0.pop_clip();
    }

    fn push_group(&mut self, mut group: GroupRef<'_>) {
        group.filters = FilterEffectsRef::Chain(&[]);
        self.0.push_group(group);
    }

    fn pop_group(&mut self) {
        self.0.pop_group();
    }

    fn fill(&mut self, draw: FillRef<'_>) {
        self.0.fill(draw);
    }

    fn stroke(&mut self, draw: StrokeRef<'_>) {
        self.0.stroke(draw);
    }

    fn glyph_run(
        &mut self,
        draw: GlyphRunRef<'_>,
        glyphs: &mut dyn Iterator<Item = Glyph>,
    ) {
        self.0.glyph_run(draw, glyphs);
    }

    fn blurred_rounded_rect(&mut self, draw: BlurredRoundedRect) {
        self.0.blurred_rounded_rect(draw);
    }
}

/// The laid-out Typst frame, ready to be rendered.
///
/// Add [`UiScene`] or [`WorldScene`] to control which coordinate
/// space this entity renders in.
#[derive(Component, Default)]
#[require(LayoutTask)]
pub struct VelystFrame(pub Option<Frame>);

/// Stores a [`Kanva`] built from the last laid-out Typst frame.
///
/// Add this alongside [`UiScene`] or [`WorldScene`] to opt into kanva
/// rendering. Mutate `path_mods` / `group_mods` each frame via their
/// builder methods and mark this component changed to trigger a
/// re-render without a Typst recompile.
#[derive(Component, Default, Deref, DerefMut)]
pub struct VelystKanva(pub Kanva);

/// Marker: render this entity's [`VelystFrame`] in Bevy UI
/// coordinates.
///
/// Requires [`UiVelloScene`] and [`ContentSize`] which are inserted
/// automatically.
#[derive(Component, Default)]
#[require(VelystFrame, UiVelloScene, ContentSize)]
pub struct UiScene;

/// Marker: render this entity's [`VelystFrame`] in world coordinates
/// via Bevy's [`Transform`].
///
/// Requires [`VelloScene2d`] which is inserted automatically.
#[derive(Component, Default)]
#[require(VelystFrame, VelloScene2d)]
pub struct WorldScene {
    /// Normalized anchor point within the scene (0..1 in each axis).
    /// `(0, 0)` = top-left origin, `(0.5, 0.5)` = center.
    pub anchor: Vec2,
    /// Optional width constraint for Typst layout (in points).
    pub width: Option<f64>,
    /// Optional height constraint for Typst layout (in points).
    pub height: Option<f64>,
}

impl WorldScene {
    pub fn with_anchor(mut self, anchor: Vec2) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn with_width(mut self, width: impl Into<f64>) -> Self {
        self.width = Some(width.into());
        self
    }

    pub fn with_height(mut self, height: impl Into<f64>) -> Self {
        self.height = Some(height.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VelystPlugin;
    use crate::asset::VelystSource;
    use crate::func::{TypstFuncAppExt, VelystFunc};
    use crate::testing::{text_of, update_until};
    use imaging::Filter;
    use imaging::peniko::Color;

    crate::typst_func!(
        "main",
        struct CountFunc {},
        positional_args { count: i64 },
    );

    /// An app showing `main(count)` from a source that takes a while
    /// to lay out a count of one.
    fn count_app(compile: VelystCompile) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystPlugin,
        ))
        .insert_resource(compile)
        .register_typst_func::<CountFunc>();
        let source = VelystSource::new(
            "count.typ",
            "#let main(count) = {
                if count == 1 { for _ in range(5000000) {} }
                [#count]
            }",
        )
        .unwrap();
        let handle = app
            .world_mut()
            .resource_mut::<Assets<VelystSource>>()
            .add(source);
        let shown = app
            .world_mut()
            .spawn((
                VelystFunc::new(handle, CountFunc { count: 0 }),
                WorldScene::default(),
                Visibility::default(),
                Aabb::default(),
            ))
            .id();
        (app, shown)
    }

    #[test]
    fn a_world_scene_s_bounds_and_drawing_follow_its_frame_and_anchor()
     {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystPlugin,
        ));
        let size = Size::new(Abs::pt(100.0), Abs::pt(50.0));
        let scene = app
            .world_mut()
            .spawn((
                WorldScene::default(),
                VelystFrame(Some(Frame::hard(size))),
                Aabb::default(),
            ))
            .id();
        app.update();
        let aabb = app.world().get::<Aabb>(scene).unwrap();
        assert_eq!(aabb.center, Vec3A::new(50.0, -25.0, 0.0));
        assert_eq!(aabb.half_extents, Vec3A::new(50.0, 25.0, 0.0));

        app.world_mut()
            .get_mut::<WorldScene>(scene)
            .unwrap()
            .anchor = Vec2::splat(0.5);
        let rendered = |app: &App| {
            app.world()
                .entity(scene)
                .get_change_ticks::<VelloScene2d>()
                .unwrap()
                .changed
        };
        let before = rendered(&app);
        app.update();
        let aabb = app.world().get::<Aabb>(scene).unwrap();
        assert_eq!(aabb.center, Vec3A::ZERO);
        // The scene is drawn again at the new anchor.
        assert_ne!(rendered(&app), before);
    }

    fn shown_text(app: &App, shown: Entity) -> Option<String> {
        let frame = app.world().get::<VelystFrame>(shown)?;
        frame.0.as_ref().map(text_of)
    }

    fn set_count(app: &mut App, shown: Entity, count: i64) {
        app.world_mut()
            .get_mut::<VelystFunc<CountFunc>>(shown)
            .unwrap()
            .data
            .count = count;
    }

    #[test]
    fn content_changed_during_a_layout_shows_after_it() {
        let (mut app, shown) = count_app(VelystCompile::Asynchronous);
        update_until(&mut app, |app| {
            shown_text(app, shown).as_deref() == Some("0")
        });

        set_count(&mut app, shown, 1);
        app.update();
        let task = app.world().get::<LayoutTask>(shown).unwrap();
        assert!(task.running.is_some(), "laying out the slow one");
        set_count(&mut app, shown, 2);
        update_until(&mut app, |app| {
            shown_text(app, shown).as_deref() == Some("2")
        });
    }

    #[test]
    fn a_synchronous_layout_shows_in_the_update_that_requests_it() {
        let (mut app, shown) = count_app(VelystCompile::Synchronous);
        // Added, then evaluated, then compiled and laid out.
        app.update();
        app.update();
        assert_eq!(shown_text(&app, shown).as_deref(), Some("0"));

        set_count(&mut app, shown, 1);
        app.update();
        assert_eq!(shown_text(&app, shown).as_deref(), Some("1"));
    }

    #[test]
    fn filtered_group_draws_unfiltered() {
        let mut inner = VelloScene::new();
        let mut sink = VelloSceneSink::new(
            &mut inner,
            Rect::new(0.0, 0.0, 32.0, 32.0),
        );
        let mut unfiltered = Unfiltered(&mut sink);
        unfiltered.push_group(
            GroupRef::new().with_filters(&[Filter::blur(2.0)]),
        );
        unfiltered.fill(FillRef::new(
            Rect::new(4.0, 4.0, 28.0, 28.0),
            Color::WHITE,
        ));
        unfiltered.pop_group();

        assert!(sink.finish().is_ok());
        assert!(!inner.native().encoding().is_empty());
    }
}
