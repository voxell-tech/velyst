use std::marker::PhantomData;

use bevy::prelude::*;
use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use velyst_world::{
    Compiled, OwnedTypstWorld, PagedDocument, TypstDocument,
    TypstWorld, VelystWorld,
};

use crate::{VelystCompile, VelystSet};

/// Compiles every entity's [`VelystDocument<T>`] and inserts the
/// [`ProcessDocument::Output`] of each compile on the entity. An
/// entity compiles one document at a time: a document changed during
/// a compile is compiled after it, and the versions in between are
/// skipped. Requires [`VelystPlugin`](crate::VelystPlugin).
pub struct VelystDocumentPlugin<T>(PhantomData<T>);

impl<T> Default for VelystDocumentPlugin<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<T: ProcessDocument> Plugin for VelystDocumentPlugin<T> {
    fn build(&self, app: &mut App) {
        app.init_resource::<VelystCompile>().add_systems(
            PostUpdate,
            (apply_documents::<T>, compile_documents::<T>)
                .chain()
                .in_set(VelystSet::Compile),
        );
    }
}

/// An app's input to a [`VelystDocument`], and the post-processing of
/// its compiles.
pub trait ProcessDocument: Clone + Send + Sync + 'static {
    /// The component inserted on the document's entity.
    type Output: Component;

    /// Builds the output of `compiled`, the compile of `document`
    /// with this input. Runs on the compile's task, or in the update
    /// with [`VelystCompile::Synchronous`].
    fn process(
        self,
        document: &TypstDocument,
        compiled: Compiled<PagedDocument>,
    ) -> Self::Output;
}

/// A Typst document compiled on its entity, with the input its
/// compiles are processed with. Compiled again whenever it changes.
#[derive(Component, Clone)]
#[require(DocumentTask<T>)]
pub struct VelystDocument<T: ProcessDocument> {
    pub document: TypstDocument,
    pub input: T,
}

/// An entity's in-flight compile, and the latest document requested
/// while it runs, which is spawned when the task completes. Documents
/// requested in between are skipped.
#[derive(Component)]
struct DocumentTask<T: ProcessDocument> {
    running: Option<Task<T::Output>>,
    next: Option<VelystDocument<T>>,
}

impl<T: ProcessDocument> Default for DocumentTask<T> {
    fn default() -> Self {
        Self {
            running: None,
            next: None,
        }
    }
}

fn compile_documents<T: ProcessDocument>(
    mut commands: Commands,
    world: VelystWorld,
    compile: Res<VelystCompile>,
    mut q_documents: Query<
        (Entity, &VelystDocument<T>, &mut DocumentTask<T>),
        Changed<VelystDocument<T>>,
    >,
) {
    for (entity, document, mut task) in q_documents.iter_mut() {
        match *compile {
            VelystCompile::Synchronous => {
                // An in-flight task's output would be stale.
                *task = DocumentTask::default();
                let output = compile_document(
                    &world.typst(),
                    document.clone(),
                );
                commands.entity(entity).try_insert(output);
            }
            VelystCompile::Asynchronous => {
                if task.running.is_some() {
                    task.next = Some(document.clone());
                } else {
                    task.running = Some(spawn_compile(
                        world.to_owned_world(),
                        document.clone(),
                    ));
                }
            }
        }
    }
}

/// Inserts the outputs of completed compiles, and spawns the queued
/// ones.
fn apply_documents<T: ProcessDocument>(
    mut commands: Commands,
    world: VelystWorld,
    mut q_tasks: Query<(Entity, &mut DocumentTask<T>)>,
) {
    for (entity, mut task) in q_tasks.iter_mut() {
        let Some(output) =
            task.running.as_mut().and_then(check_ready)
        else {
            continue;
        };
        task.running = task.next.take().map(|document| {
            spawn_compile(world.to_owned_world(), document)
        });
        commands.entity(entity).try_insert(output);
    }
}

fn spawn_compile<T: ProcessDocument>(
    world: OwnedTypstWorld,
    document: VelystDocument<T>,
) -> Task<T::Output> {
    AsyncComputeTaskPool::get().spawn(async move {
        compile_document(&world.as_world(), document)
    })
}

fn compile_document<T: ProcessDocument>(
    world: &TypstWorld,
    VelystDocument { document, input }: VelystDocument<T>,
) -> T::Output {
    let compiled = world.compile(&document);
    input.process(&document, compiled)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use typst::syntax::{FileId, RootedPath, Source, VirtualPath};

    use super::*;
    use crate::VelystPlugin;
    use crate::testing::{text_of, update_until};

    /// A version of a document showing its number.
    #[derive(Clone)]
    struct Version {
        number: u64,
        /// Held until the output is dropped.
        token: Arc<()>,
        /// Locked by a test to keep the compile in flight. The
        /// compile waits after Typst returns, since an update's
        /// `comemo::evict` waits on a compile blocked inside Typst.
        gate: Arc<Mutex<()>>,
    }

    impl Version {
        fn new(number: u64) -> Self {
            Self {
                number,
                token: Arc::default(),
                gate: Arc::default(),
            }
        }
    }

    #[derive(Component)]
    struct Shown {
        number: u64,
        text: Option<String>,
        _token: Arc<()>,
    }

    impl ProcessDocument for Version {
        type Output = Shown;

        fn process(
            self,
            _: &TypstDocument,
            compiled: Compiled<PagedDocument>,
        ) -> Shown {
            drop(self.gate.lock());
            Shown {
                number: self.number,
                text: compiled.output.ok().map(|document| {
                    text_of(&document.pages()[0].frame)
                }),
                _token: self.token,
            }
        }
    }

    /// The numbers [`Shown`] took, in order.
    #[derive(Resource, Default)]
    struct History(Vec<u64>);

    fn record(
        mut history: ResMut<History>,
        q_shown: Query<&Shown, Changed<Shown>>,
    ) {
        history.0.extend(q_shown.iter().map(|shown| shown.number));
    }

    fn document(number: u64) -> TypstDocument {
        let id = FileId::new(RootedPath::new(
            typst::syntax::VirtualRoot::Project,
            VirtualPath::new("main.typ").unwrap(),
        ));
        TypstDocument::new(Source::new(
            id,
            format!("#set page(width: auto, height: auto)\n{number}"),
        ))
    }

    fn document_app(
        compile: VelystCompile,
        input: Version,
    ) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            VelystPlugin,
            VelystDocumentPlugin::<Version>::default(),
        ))
        .insert_resource(compile)
        .init_resource::<History>()
        .add_systems(Last, record);
        let entity = app
            .world_mut()
            .spawn(VelystDocument {
                document: document(input.number),
                input,
            })
            .id();
        (app, entity)
    }

    fn set_number(app: &mut App, entity: Entity, number: u64) {
        let mut shown = app
            .world_mut()
            .get_mut::<VelystDocument<Version>>(entity)
            .unwrap();
        shown.document = document(number);
        shown.input.number = number;
    }

    fn shown_number(app: &App, entity: Entity) -> Option<u64> {
        app.world().get::<Shown>(entity).map(|shown| shown.number)
    }

    #[test]
    fn only_the_latest_document_requested_during_a_compile_is_compiled()
     {
        let input = Version::new(1);
        let gate = input.gate.clone();
        let closed = gate.lock().unwrap();
        let (mut app, entity) =
            document_app(VelystCompile::Asynchronous, input);
        app.update();
        for number in [2, 3] {
            set_number(&mut app, entity, number);
            app.update();
        }
        drop(closed);

        update_until(&mut app, |app| {
            shown_number(app, entity) == Some(3)
        });
        assert_eq!(app.world().resource::<History>().0, [1, 3]);
        let shown = app.world().get::<Shown>(entity).unwrap();
        assert_eq!(shown.text.as_deref(), Some("3"));
    }

    #[test]
    fn a_synchronous_compile_is_inserted_in_the_update_that_requests_it()
     {
        let (mut app, entity) =
            document_app(VelystCompile::Synchronous, Version::new(1));
        app.update();
        assert_eq!(shown_number(&app, entity), Some(1));

        set_number(&mut app, entity, 2);
        app.update();
        assert_eq!(shown_number(&app, entity), Some(2));
    }

    #[test]
    fn a_despawned_entity_s_compile_output_is_dropped() {
        let input = Version::new(1);
        let token = input.token.clone();
        let gate = input.gate.clone();
        let closed = gate.lock().unwrap();
        let (mut app, entity) =
            document_app(VelystCompile::Asynchronous, input);
        app.update();
        app.world_mut().despawn(entity);
        app.update();
        drop(closed);

        update_until(&mut app, |_| Arc::strong_count(&token) == 1);
    }
}
