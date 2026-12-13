//! A keyed map that publishes its changes: the rows now, then each change, one at a time.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::schema::codec::{Object, Writer, unknown_tag};
use crate::schema::representation::{RUST_PARAMETERS, RUST_TYPE};
use crate::schema::{
    DocumentBuilder, JsonCodec, PropertySignature, Representation, Schema, SchemaError,
};

/// One change to a keyed list, as `LiveMap.Change(Row, Id)` from `@rsfx/effect` describes it. A
/// contract that holds `LiveMap.Change(Todo, Schema.String)` imports as `MapChange<Todo, String>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum MapChange<Row, Id> {
    /// Every row: what a reader holds is replaced by these.
    Snapshot {
        rows: Vec<Row>,
    },
    /// A row added, or put in place of the one with its id.
    Upsert {
        row: Row,
    },
    Remove {
        id: Id,
    },
}

/// The union `LiveMap.Change(Row, Id)` writes, with the mark that makes it this type again.
impl<Row: Schema, Id: Schema> Schema for MapChange<Row, Id> {
    fn representation(builder: &mut DocumentBuilder) -> Representation {
        let row = Row::representation(builder);
        let id = Id::representation(builder);
        let member = |tag: &str, key: &str, ty| {
            Representation::objects(vec![
                PropertySignature::new("_tag", Representation::string_literal(tag), false),
                PropertySignature::new(key, ty, false),
            ])
        };
        let mut change = Representation::union(vec![
            member("Snapshot", "rows", Representation::array(row.clone())),
            member("Upsert", "row", row),
            member("Remove", "id", id),
        ]);
        if let Some(annotations) = change.annotations_mut() {
            let annotations = annotations.get_or_insert_with(Default::default);
            annotations.insert(RUST_TYPE.into(), "rsfx::MapChange".into());
            annotations.insert(
                RUST_PARAMETERS.into(),
                serde_json::json!([[1, "row"], [2, "id"]]),
            );
        }
        change
    }
}

impl<Row: JsonCodec, Id: JsonCodec> JsonCodec for MapChange<Row, Id> {
    fn from_json(json: Value) -> Result<Self, SchemaError> {
        let mut object = Object::new(json)?;
        let change = match object.take_tag("_tag")?.as_str() {
            "Snapshot" => object.required("rows").map(|rows| Self::Snapshot { rows }),
            "Upsert" => object.required("row").map(|row| Self::Upsert { row }),
            "Remove" => object.required("id").map(|id| Self::Remove { id }),
            other => return Err(unknown_tag("_tag", other)),
        };
        change.ok_or_else(|| object.error())
    }

    fn to_json(&self) -> Value {
        let mut object = Writer::new();
        match self {
            Self::Snapshot { rows } => {
                object.tag("_tag", "Snapshot");
                object.required("rows", rows);
            }
            Self::Upsert { row } => {
                object.tag("_tag", "Upsert");
                object.required("row", row);
            }
            Self::Remove { id } => {
                object.tag("_tag", "Remove");
                object.required("id", id);
            }
        }
        object.finish()
    }
}

/// How many changes a reader may fall behind by before it gets a fresh snapshot instead.
const DEFAULT_BUFFER: usize = 256;

/// Rows keyed by id whose changes are published, as [`SubscriptionRef`](crate::SubscriptionRef)
/// publishes a whole value. [`changes`] streams a [`MapChange::Snapshot`] of the rows now, then an
/// `Upsert` or `Remove` for each change, so a streaming RPC that returns it serves a screen's list
/// with one row's worth of data per change:
///
/// ```ignore
/// let todos = LiveMap::new(|todo: &Todo| todo.id.clone());
/// server.handle_stream(move |_: WatchTodos, _| todos.changes().map(Ok))
/// ```
///
/// Clones share one map. Each change applies and is queued for every reader under one lock, so a
/// reader that applies its changes in order to its snapshot always holds the map as it is. A reader
/// more than [`with_buffer`] changes behind drops them for one fresh snapshot, so a slow screen
/// costs a bounded amount of memory. Snapshots list rows in id order; a screen orders them itself.
///
/// [`changes`]: LiveMap::changes
/// [`with_buffer`]: LiveMap::with_buffer
pub struct LiveMap<Id, Row> {
    shared: Arc<Mutex<Shared<Id, Row>>>,
}

struct Shared<Id, Row> {
    rows: BTreeMap<Id, Row>,
    id_of: fn(&Row) -> Id,
    buffer: usize,
    readers: HashMap<u64, Reader<Id, Row>>,
    next_reader: u64,
}

struct Reader<Id, Row> {
    queue: VecDeque<MapChange<Row, Id>>,
    /// Its next change is a snapshot of the rows then.
    resync: bool,
    waker: Option<Waker>,
}

impl<Id, Row> Clone for LiveMap<Id, Row> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<Id: Ord + Clone, Row: Clone> LiveMap<Id, Row> {
    /// An empty map whose rows are keyed by `id_of`.
    pub fn new(id_of: fn(&Row) -> Id) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                rows: BTreeMap::new(),
                id_of,
                buffer: DEFAULT_BUFFER,
                readers: HashMap::new(),
                next_reader: 0,
            })),
        }
    }

    /// Lets a reader fall `changes` behind before it gets a fresh snapshot. Defaults to 256.
    pub fn with_buffer(self, changes: usize) -> Self {
        self.lock().buffer = changes.max(1);
        self
    }

    pub fn get(&self, id: &Id) -> Option<Row> {
        self.lock().rows.get(id).cloned()
    }

    /// Every row, in id order.
    pub fn rows(&self) -> Vec<Row> {
        self.lock().rows.values().cloned().collect()
    }

    /// Adds `row`, or puts it in place of the row with its id.
    pub fn upsert(&self, row: Row) {
        let mut shared = self.lock();
        let id = (shared.id_of)(&row);
        shared.rows.insert(id, row.clone());
        shared.publish(MapChange::Upsert { row });
    }

    /// Removes the row with `id`, answering it. Removing a missing row publishes nothing.
    pub fn remove(&self, id: &Id) -> Option<Row> {
        let mut shared = self.lock();
        let removed = shared.rows.remove(id)?;
        shared.publish(MapChange::Remove { id: id.clone() });
        Some(removed)
    }

    /// Changes the row with `id` and publishes it, answering what `f` returns, or `None` when
    /// there is no such row. `f` must keep the row's id and must not use this map, whose lock it
    /// runs under. If `f` panics, the row stays as it was.
    pub fn update<B>(&self, id: &Id, f: impl FnOnce(&mut Row) -> B) -> Option<B> {
        let mut shared = self.lock();
        let mut row = shared.rows.get(id)?.clone();
        let answer = f(&mut row);
        debug_assert!((shared.id_of)(&row) == *id, "`update` changed the row's id");
        shared.rows.insert(id.clone(), row.clone());
        shared.publish(MapChange::Upsert { row });
        Some(answer)
    }

    /// Replaces every row, and sends every reader a snapshot in place of what it had queued.
    pub fn set(&self, rows: impl IntoIterator<Item = Row>) {
        let mut shared = self.lock();
        let id_of = shared.id_of;
        shared.rows = rows.into_iter().map(|row| (id_of(&row), row)).collect();
        for reader in shared.readers.values_mut() {
            reader.queue.clear();
            reader.resync = true;
            if let Some(waker) = reader.waker.take() {
                waker.wake();
            }
        }
    }

    /// Makes the rows exactly `rows`, publishing a `Remove` for each row gone and an `Upsert` for
    /// each row added or changed, under one lock. A row equal to the one it replaces publishes
    /// nothing, so a list read again in full costs its readers only what changed.
    pub fn sync(&self, rows: impl IntoIterator<Item = Row>)
    where
        Row: PartialEq,
    {
        let mut shared = self.lock();
        let id_of = shared.id_of;
        let next = rows
            .into_iter()
            .map(|row| (id_of(&row), row))
            .collect::<BTreeMap<_, _>>();
        let removed = shared
            .rows
            .keys()
            .filter(|id| !next.contains_key(id))
            .map(|id| MapChange::Remove { id: id.clone() });
        let upserted = next
            .iter()
            .filter(|(id, row)| shared.rows.get(id) != Some(row))
            .map(|(_, row)| MapChange::Upsert { row: row.clone() });
        let changes = removed.chain(upserted).collect::<Vec<_>>();
        shared.rows = next;
        for change in changes {
            shared.publish(change);
        }
    }

    /// A snapshot of the rows now, then each change.
    pub fn changes(&self) -> MapChanges<Id, Row> {
        let mut shared = self.lock();
        let id = shared.next_reader;
        shared.next_reader += 1;
        shared.readers.insert(
            id,
            Reader {
                queue: VecDeque::new(),
                resync: true,
                waker: None,
            },
        );
        MapChanges {
            map: self.clone(),
            id,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared<Id, Row>> {
        // Effect has no poisoning; a panic in `update`'s closure leaves the row as it got.
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl<Id: Clone, Row: Clone> Shared<Id, Row> {
    fn publish(&mut self, change: MapChange<Row, Id>) {
        let buffer = self.buffer;
        for reader in self.readers.values_mut() {
            if reader.resync {
                // Its snapshot, taken when it next reads, holds this change already.
            } else if reader.queue.len() >= buffer {
                reader.queue.clear();
                reader.resync = true;
            } else {
                reader.queue.push_back(change.clone());
            }
            if let Some(waker) = reader.waker.take() {
                waker.wake();
            }
        }
    }
}

impl<Id, Row> fmt::Debug for LiveMap<Id, Row> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveMap").finish_non_exhaustive()
    }
}

/// [`LiveMap::changes`]. It never ends on its own: it keeps its map alive.
pub struct MapChanges<Id, Row> {
    map: LiveMap<Id, Row>,
    id: u64,
}

impl<Id: Ord + Clone, Row: Clone> Stream for MapChanges<Id, Row> {
    type Item = MapChange<Row, Id>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut shared = self.map.lock();
        let Shared { rows, readers, .. } = &mut *shared;
        let reader = readers
            .get_mut(&self.id)
            .expect("a reader is registered until dropped");
        if reader.resync {
            reader.resync = false;
            reader.queue.clear();
            let rows = rows.values().cloned().collect();
            return Poll::Ready(Some(MapChange::Snapshot { rows }));
        }
        match reader.queue.pop_front() {
            Some(change) => Poll::Ready(Some(change)),
            None => {
                match &mut reader.waker {
                    Some(waker) => waker.clone_from(context.waker()),
                    None => reader.waker = Some(context.waker().clone()),
                }
                Poll::Pending
            }
        }
    }
}

impl<Id, Row> Drop for MapChanges<Id, Row> {
    fn drop(&mut self) {
        let mut shared = self
            .map
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        shared.readers.remove(&self.id);
    }
}

impl<Id, Row> fmt::Debug for MapChanges<Id, Row> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MapChanges").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Todo {
        id: u32,
        title: &'static str,
        /// Only goes up for an id, so a reader can tell a stale row from a newer one.
        version: u32,
    }

    fn todos() -> LiveMap<u32, Todo> {
        LiveMap::new(|todo: &Todo| todo.id)
    }

    fn todo(id: u32, title: &'static str) -> Todo {
        Todo {
            id,
            title,
            version: 0,
        }
    }

    async fn next<Id: Ord + Clone, Row: Clone>(
        changes: &mut MapChanges<Id, Row>,
    ) -> MapChange<Row, Id> {
        poll_fn(|context| Pin::new(&mut *changes).poll_next(context))
            .await
            .expect("changes never end")
    }

    fn pending<Id: Ord + Clone, Row: Clone>(changes: &mut MapChanges<Id, Row>) -> bool {
        let mut context = Context::from_waker(Waker::noop());
        Pin::new(changes).poll_next(&mut context).is_pending()
    }

    /// What a screen does with each change, failing on a row older than one it already saw.
    fn apply(
        model: &mut BTreeMap<u32, Todo>,
        seen: &mut HashMap<u32, u32>,
        change: MapChange<Todo, u32>,
    ) {
        let mut see = |row: &Todo| {
            let last = seen.entry(row.id).or_default();
            assert!(
                row.version >= *last,
                "a stale row after a newer one: {row:?}"
            );
            *last = row.version;
        };
        match change {
            MapChange::Snapshot { rows } => {
                rows.iter().for_each(&mut see);
                *model = rows.into_iter().map(|row| (row.id, row)).collect();
            }
            MapChange::Upsert { row } => {
                see(&row);
                model.insert(row.id, row);
            }
            MapChange::Remove { id } => {
                model.remove(&id);
            }
        }
    }

    #[tokio::test]
    async fn a_snapshot_then_each_change_in_order() {
        let map = todos();
        map.upsert(todo(1, "a"));
        let mut changes = map.changes();
        assert_eq!(
            next(&mut changes).await,
            MapChange::Snapshot {
                rows: vec![todo(1, "a")]
            }
        );
        map.upsert(todo(2, "b"));
        map.update(&1, |row| row.title = "a!");
        map.remove(&2);
        assert_eq!(map.remove(&9), None);
        assert_eq!(
            next(&mut changes).await,
            MapChange::Upsert { row: todo(2, "b") }
        );
        assert_eq!(
            next(&mut changes).await,
            MapChange::Upsert { row: todo(1, "a!") }
        );
        assert_eq!(next(&mut changes).await, MapChange::Remove { id: 2 });
        assert!(pending(&mut changes));
    }

    #[tokio::test]
    async fn sync_publishes_only_what_changed() {
        let map = todos();
        map.set([todo(1, "a"), todo(2, "b"), todo(3, "c")]);
        let mut changes = map.changes();
        next(&mut changes).await;

        map.sync([todo(1, "a"), todo(2, "b!"), todo(4, "d")]);
        assert_eq!(next(&mut changes).await, MapChange::Remove { id: 3 });
        assert_eq!(
            next(&mut changes).await,
            MapChange::Upsert { row: todo(2, "b!") }
        );
        assert_eq!(
            next(&mut changes).await,
            MapChange::Upsert { row: todo(4, "d") }
        );
        assert!(pending(&mut changes));
        assert_eq!(map.rows(), [todo(1, "a"), todo(2, "b!"), todo(4, "d")]);

        map.sync(map.rows());
        assert!(pending(&mut changes));
    }

    #[tokio::test]
    async fn an_update_that_panics_changes_nothing() {
        let map = todos();
        map.upsert(todo(1, "a"));
        let mut changes = map.changes();
        next(&mut changes).await;
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            map.update(&1, |row| {
                row.title = "half done";
                panic!("the closure fails");
            })
        }));
        assert!(panicked.is_err());
        assert_eq!(map.get(&1), Some(todo(1, "a")));
        assert!(pending(&mut changes));
        map.update(&1, |row| row.title = "a!");
        assert_eq!(
            next(&mut changes).await,
            MapChange::Upsert { row: todo(1, "a!") }
        );
    }

    #[tokio::test]
    async fn a_reader_that_falls_behind_gets_one_fresh_snapshot() {
        let map = todos().with_buffer(2);
        let mut changes = map.changes();
        assert_eq!(
            next(&mut changes).await,
            MapChange::Snapshot { rows: vec![] }
        );
        for id in 1..=5 {
            map.upsert(todo(id, "x"));
        }
        let MapChange::Snapshot { rows } = next(&mut changes).await else {
            panic!("a reader three changes past its buffer of two gets a snapshot");
        };
        assert_eq!(rows.len(), 5);
        assert!(pending(&mut changes));
        map.remove(&3);
        assert_eq!(next(&mut changes).await, MapChange::Remove { id: 3 });
    }

    #[tokio::test]
    async fn set_sends_a_snapshot_in_place_of_what_was_queued() {
        let map = todos();
        let mut changes = map.changes();
        next(&mut changes).await;
        map.upsert(todo(1, "gone"));
        map.set([todo(2, "b"), todo(3, "c")]);
        assert_eq!(
            next(&mut changes).await,
            MapChange::Snapshot {
                rows: vec![todo(2, "b"), todo(3, "c")]
            }
        );
        assert!(pending(&mut changes));
    }

    /// Readers that apply what they get hold the map as it is, however writes interleave with
    /// their reads and their snapshots.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn readers_follow_concurrent_writes_exactly() {
        const DONE: u32 = u32::MAX;
        let map = todos().with_buffer(4);
        // Each reader takes its first snapshot now, then reads slower than the writers write, so
        // it falls behind and reads fresh snapshots between changes.
        let reader = |map: LiveMap<u32, Todo>| {
            let mut changes = map.changes();
            let (mut model, mut seen) = (BTreeMap::new(), HashMap::new());
            let mut context = Context::from_waker(Waker::noop());
            let Poll::Ready(Some(first)) = Pin::new(&mut changes).poll_next(&mut context) else {
                panic!("a new reader has a snapshot ready");
            };
            apply(&mut model, &mut seen, first);
            tokio::spawn(async move {
                let mut snapshots = 0;
                while !model.contains_key(&DONE) {
                    let change = next(&mut changes).await;
                    snapshots += usize::from(matches!(change, MapChange::Snapshot { .. }));
                    apply(&mut model, &mut seen, change);
                    tokio::time::sleep(std::time::Duration::from_micros(100)).await;
                }
                (model, snapshots)
            })
        };
        let early = reader(map.clone());
        let writers: Vec<_> = (0..4u32)
            .map(|writer| {
                let map = map.clone();
                tokio::spawn(async move {
                    for step in 0..2000u32 {
                        let id = writer * 1000 + step % 50;
                        match step % 3 {
                            0 | 1 => map.upsert(Todo {
                                id,
                                title: "x",
                                version: step,
                            }),
                            _ => drop(map.remove(&id)),
                        }
                        if step % 16 == 0 {
                            tokio::task::yield_now().await;
                        }
                    }
                })
            })
            .collect();
        let late = reader(map.clone());
        for writer in writers {
            writer.await.unwrap();
        }
        map.upsert(todo(DONE, "done"));
        let expected: BTreeMap<u32, Todo> =
            map.rows().into_iter().map(|row| (row.id, row)).collect();
        let (early, snapshots) = early.await.unwrap();
        assert!(snapshots > 0, "the early reader fell behind");
        assert_eq!(early, expected);
        assert_eq!(late.await.unwrap().0, expected);
    }

    #[test]
    fn a_dropped_reader_unsubscribes() {
        let map = todos();
        let kept = map.changes();
        drop(map.changes());
        map.upsert(todo(1, "a"));
        assert_eq!(map.lock().readers.len(), 1);
        drop(kept);
        assert!(map.lock().readers.is_empty());
    }

    #[test]
    fn changes_cross_as_effect_sends_them() {
        let change: MapChange<u32, String> = MapChange::Remove { id: "a".into() };
        let json = serde_json::json!({ "_tag": "Remove", "id": "a" });
        assert_eq!(serde_json::to_value(&change).unwrap(), json);
        assert_eq!(change.to_json(), json);
        let snapshot = serde_json::json!({ "_tag": "Snapshot", "rows": [1, 2] });
        assert_eq!(
            MapChange::<u32, String>::from_json(snapshot).unwrap(),
            MapChange::Snapshot { rows: vec![1, 2] }
        );
        assert!(
            MapChange::<u32, String>::from_json(serde_json::json!({ "_tag": "Upsert" })).is_err()
        );
    }

    /// Generated RPCs check what they send and get through the type's schema.
    #[test]
    fn changes_check_against_their_schema() {
        let change: MapChange<u32, String> = MapChange::Upsert { row: 7 };
        let json = crate::schema::encode(&change).unwrap();
        assert_eq!(json, serde_json::json!({ "_tag": "Upsert", "row": 7 }));
        assert_eq!(
            crate::schema::decode::<MapChange<u32, String>>(json).unwrap(),
            change
        );
        let wrong = serde_json::json!({ "_tag": "Remove", "id": 7 });
        assert!(crate::schema::decode::<MapChange<u32, String>>(wrong).is_err());
    }
}
