//! Keeps todos. Imports each type from the file that defines it.

rsfx::import!({ Todo, TodoNotFound } from "@acme/contracts/todos");
rsfx::import!({ TodoId, Revision } from "@acme/contracts/ids");
rsfx::import!({ TickerName } from "@acme/contracts");

/// Both are `Schema.String`, exported by files that do not import each other, so each is its own
/// type: were one a re-export of the other, these impls would conflict.
pub trait OwnType {}
impl OwnType for Revision {}
impl OwnType for TickerName {}

#[derive(Default)]
pub struct Store {
    todos: Vec<Todo>,
}

impl Store {
    pub fn insert(&mut self, todo: Todo) {
        self.todos.push(todo);
    }

    pub fn get(&self, id: &TodoId) -> Result<&Todo, TodoNotFound> {
        self.todos
            .iter()
            .find(|todo| todo.id == *id)
            .ok_or_else(|| TodoNotFound { id: id.clone() })
    }
}
