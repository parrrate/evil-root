use std::{
    cell::UnsafeCell,
    marker::PhantomData,
    pin::Pin,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering, fence},
};

const MAX_REFCOUNT: usize = (isize::MAX) as usize;

struct OwnNode<O, S> {
    owned: Option<O>,
    prev: NonNull<Node<O, S>>,
    next: NonNull<Node<O, S>>,
}

pub struct Node<O, S> {
    root: NonNull<Node<O, S>>,
    ctr: AtomicUsize,
    own: UnsafeCell<OwnNode<O, S>>,
    shared: S,
}

impl<O, S> Node<O, S> {
    fn new_root(shared: S) -> NonNull<Self> {
        let boxed = Box::<Self>::new_uninit();
        let node = unsafe { NonNull::new_unchecked(Box::into_raw(boxed)) }.cast();
        unsafe {
            node.write(Self {
                root: node,
                ctr: AtomicUsize::new(1),
                own: UnsafeCell::new(OwnNode {
                    owned: None,
                    prev: node,
                    next: node,
                }),
                shared,
            })
        };
        node
    }

    unsafe fn new_insert(root: NonNull<Self>, owned: O, shared: S) -> NonNull<Self> {
        unsafe { root.as_ref().increase_ctr() };
        let next = root;
        let prev = unsafe { (*next.as_ref().own.get()).prev };
        let boxed = Box::new(Node {
            root,
            ctr: AtomicUsize::new(1),
            own: UnsafeCell::new(OwnNode {
                owned: Some(owned),
                prev,
                next,
            }),
            shared,
        });
        let node = unsafe { NonNull::new_unchecked(Box::into_raw(boxed)) };
        unsafe { (*next.as_ref().own.get()).prev = node };
        unsafe { (*prev.as_ref().own.get()).next = node };
        node
    }

    fn increase_ctr(&self) {
        let old_count = self.ctr.fetch_add(1, Ordering::Relaxed);
        assert!(old_count > 0);
        if old_count > MAX_REFCOUNT {
            std::process::abort();
        }
    }

    fn decrease_ctr(&self) -> bool {
        let old_count = self.ctr.fetch_sub(1, Ordering::Release);
        assert!(old_count > 0);
        if old_count > MAX_REFCOUNT {
            std::process::abort();
        }
        old_count == 1
    }

    unsafe fn drop_self(node: NonNull<Self>) {
        if unsafe { node.as_ref().decrease_ctr() } {
            fence(Ordering::Acquire);
            let root = unsafe { node.as_ref().root };
            if node != root {
                unsafe { Node::drop_self(root) };
            }
            drop(unsafe { Box::from_raw(node.as_ptr()) });
        }
    }
}

pub struct Shared<'a, O, S> {
    node: NonNull<Node<O, S>>,
    _borrow: PhantomData<&'a (O, S)>,
}

impl<'a, O, S> Shared<'a, O, S> {
    unsafe fn new(node: NonNull<Node<O, S>>) -> Self {
        Self {
            node,
            _borrow: PhantomData,
        }
    }

    pub fn ptr(&self) -> NonNull<Node<O, S>> {
        self.node
    }

    pub fn handle(&self) -> Handle<O, S> {
        unsafe { self.node.as_ref().increase_ctr() };
        Handle { node: self.node }
    }

    pub fn shared(&self) -> &'a S {
        unsafe { &self.node.as_ref().shared }
    }

    unsafe fn owned_unchecked<'r#unsafe>(&self) -> &'r#unsafe O {
        unsafe { (*self.node.as_ref().own.get()).owned.as_ref() }.unwrap()
    }
}

#[repr(transparent)]
pub struct Ref<'a, O, S> {
    shared: Shared<'a, O, S>,
}

impl<'a, O, S> Ref<'a, O, S> {
    unsafe fn new_through_root(root: &'a Root<O, S>, node: NonNull<Node<O, S>>) -> Self {
        unsafe { root.root_check(node) };
        Self {
            shared: unsafe { Shared::new(node) },
        }
    }

    pub fn ptr(&self) -> NonNull<Node<O, S>> {
        self.shared.ptr()
    }

    pub fn handle(&self) -> Handle<O, S> {
        self.shared.handle()
    }

    pub fn shared(&self) -> &'a S {
        self.shared.shared()
    }

    pub fn owned(&self) -> &'a O {
        unsafe { self.shared.owned_unchecked() }
    }
}

#[repr(transparent)]
pub struct RefMut<'a, O, S> {
    shared: Shared<'a, O, S>,
    _borrow: PhantomData<&'a mut O>,
}

impl<'a, O, S> RefMut<'a, O, S> {
    unsafe fn new_through_root(root: &'a mut Root<O, S>, node: NonNull<Node<O, S>>) -> Self {
        unsafe { root.root_check(node) };
        Self {
            shared: unsafe { Shared::new(node) },
            _borrow: PhantomData,
        }
    }

    pub fn ptr(&self) -> NonNull<Node<O, S>> {
        self.shared.ptr()
    }

    pub fn handle(&self) -> Handle<O, S> {
        self.shared.handle()
    }

    pub fn shared(&self) -> &'a S {
        self.shared.shared()
    }

    pub fn owned(&self) -> &O {
        unsafe { self.shared.owned_unchecked() }
    }

    unsafe fn owned_mut_unchecked<'r#unsafe>(&mut self) -> Pin<&'r#unsafe mut O> {
        unsafe {
            Pin::new_unchecked(
                (*self.shared.node.as_ref().own.get())
                    .owned
                    .as_mut()
                    .unwrap(),
            )
        }
    }

    pub fn owned_mut(&mut self) -> Pin<&mut O> {
        unsafe { self.owned_mut_unchecked() }
    }

    pub fn into_owned_mut(mut self) -> Pin<&'a mut O> {
        unsafe { self.owned_mut_unchecked() }
    }
}

pub struct Handle<O, S> {
    node: NonNull<Node<O, S>>,
}

impl<O, S> Drop for Handle<O, S> {
    fn drop(&mut self) {
        unsafe { Node::drop_self(self.node) };
    }
}

impl<O, S> Clone for Handle<O, S> {
    fn clone(&self) -> Self {
        unsafe { self.as_shared().node.as_ref().increase_ctr() };
        Self { node: self.node }
    }
}

impl<O, S> Handle<O, S> {
    fn as_shared(&self) -> Shared<'_, O, S> {
        unsafe { Shared::new(self.node) }
    }

    pub fn ptr(&self) -> NonNull<Node<O, S>> {
        self.as_shared().ptr()
    }

    pub fn shared(&self) -> &S {
        self.as_shared().shared()
    }

    /// Turns this into a pointer, doesn't deallocate.
    ///
    /// Should eventually be reconciled via [`Handle::from_ptr`].
    pub fn into_ptr(self) -> NonNull<Node<O, S>> {
        let node = self.ptr();
        std::mem::forget(self);
        node
    }

    /// Undoes [`Handle::into_ptr`].
    ///
    /// ## Safety
    ///
    /// The pointer must have been previously acquired via [`Ptr::into_ptr`]. The pointer must not
    /// be dereferenced after being turned back into a [`Handle`].
    pub unsafe fn from_ptr(node: NonNull<Node<O, S>>) -> Self {
        Self { node }
    }
}

pub struct Root<O, S> {
    stub: NonNull<Node<O, S>>,
}

impl<O, S> Root<O, S> {
    pub fn new(shared: S) -> Self {
        Self {
            stub: Node::new_root(shared),
        }
    }

    unsafe fn root_check(&self, node: NonNull<Node<O, S>>) {
        assert!(unsafe { self.contains_node(node) });
    }

    unsafe fn contains_node(&self, node: NonNull<Node<O, S>>) -> bool {
        self.stub == unsafe { node.as_ref().root }
            && unsafe { (*node.as_ref().own.get()).owned.is_some() }
    }

    pub fn insert(&mut self, owned: O, shared: S) -> RefMut<'_, O, S> {
        let node = unsafe { Node::new_insert(self.stub, owned, shared) };
        unsafe { RefMut::new_through_root(self, node) }
    }

    pub fn contains(&self, handle: &Handle<O, S>) -> bool {
        unsafe { self.contains_node(handle.node) }
    }

    pub fn get(&self, handle: &Handle<O, S>) -> Option<Ref<'_, O, S>> {
        if self.contains(handle) {
            Some(unsafe { Ref::new_through_root(self, handle.node) })
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, handle: &Handle<O, S>) -> Option<RefMut<'_, O, S>> {
        if self.contains(handle) {
            Some(unsafe { RefMut::new_through_root(self, handle.node) })
        } else {
            None
        }
    }

    unsafe fn remove_impl<T>(
        &mut self,
        node: NonNull<Node<O, S>>,
        extract: impl FnOnce(Pin<&mut Option<O>>) -> T,
    ) -> (T, Handle<O, S>) {
        assert!(unsafe { self.contains_node(node) });
        let prev = unsafe { (*node.as_ref().own.get()).prev };
        let next = unsafe { (*node.as_ref().own.get()).next };
        unsafe { (*prev.as_ref().own.get()).next = next };
        unsafe { (*next.as_ref().own.get()).prev = prev };
        let result = extract(unsafe { Pin::new_unchecked(&mut (*node.as_ref().own.get()).owned) });
        (result, Handle { node })
    }

    pub fn remove_pinned(&mut self, handle: &Handle<O, S>) -> bool {
        if self.contains(handle) {
            unsafe { self.remove_impl(handle.node, |mut o| o.set(None)) };
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, handle: &Handle<O, S>) -> Option<O>
    where
        O: Unpin,
    {
        if self.contains(handle) {
            unsafe { self.remove_impl(handle.node, |mut o| o.take()).0 }
        } else {
            None
        }
    }

    pub fn pop_front_pinned(&mut self) -> Option<Handle<O, S>> {
        let node = unsafe { (*self.stub.as_ref().own.get()).next };
        if node == self.stub {
            None
        } else {
            Some(unsafe { self.remove_impl(node, |mut o| o.set(None)) }.1)
        }
    }

    pub fn clear(&mut self) {
        while self.pop_front_pinned().is_some() {}
    }

    fn nodes(&self) -> Nodes<O, S> {
        Nodes { node: self.stub }
    }

    fn shareds(&self) -> Shareds<'_, O, S> {
        Shareds {
            nodes: self.nodes(),
            _borrow: PhantomData,
        }
    }

    pub fn iter(&self) -> Refs<'_, O, S> {
        Refs {
            shareds: self.shareds(),
        }
    }

    pub fn iter_mut(&mut self) -> RefMuts<'_, O, S> {
        RefMuts {
            shareds: self.shareds(),
            borrow: PhantomData,
        }
    }
}

impl<O, S> Drop for Root<O, S> {
    fn drop(&mut self) {
        self.clear();
        unsafe { Node::drop_self(self.stub) };
    }
}

struct Nodes<O, S> {
    node: NonNull<Node<O, S>>,
}

impl<O, S> Iterator for Nodes<O, S> {
    type Item = NonNull<Node<O, S>>;

    fn next(&mut self) -> Option<Self::Item> {
        let next = unsafe { (*self.node.as_ref().own.get()).next };
        if unsafe { (*next.as_ref().own.get()).owned.is_some() } {
            self.node = next;
            Some(self.node)
        } else {
            None
        }
    }
}

struct Shareds<'a, O, S> {
    nodes: Nodes<O, S>,
    _borrow: PhantomData<&'a (O, S)>,
}

impl<'a, O, S> Iterator for Shareds<'a, O, S> {
    type Item = Shared<'a, O, S>;

    fn next(&mut self) -> Option<Self::Item> {
        self.nodes.next().map(|node| unsafe { Shared::new(node) })
    }
}

pub struct Refs<'a, O, S> {
    shareds: Shareds<'a, O, S>,
}

impl<'a, O, S> Iterator for Refs<'a, O, S> {
    type Item = Ref<'a, O, S>;

    fn next(&mut self) -> Option<Self::Item> {
        self.shareds.next().map(|shared| Ref { shared })
    }
}

pub struct RefMuts<'a, O, S> {
    shareds: Shareds<'a, O, S>,
    borrow: PhantomData<&'a mut O>,
}

impl<'a, O, S> Iterator for RefMuts<'a, O, S> {
    type Item = RefMut<'a, O, S>;

    fn next(&mut self) -> Option<Self::Item> {
        self.shareds.next().map(|shared| RefMut {
            shared,
            _borrow: self.borrow,
        })
    }
}

#[cfg(test)]
mod test {
    use std::sync::atomic::AtomicU64;

    use super::*;

    #[test]
    fn can_create_and_drop() {
        let _root = Root::<u64, AtomicU64>::new(0.into());
    }

    #[test]
    fn can_insert_1() {
        let mut root = Root::<u64, AtomicU64>::new(0.into());
        root.insert(1, 1.into());
    }

    #[test]
    fn can_insert_2() {
        let mut root = Root::<u64, AtomicU64>::new(0.into());
        root.insert(1, 1.into());
        root.insert(2, 2.into());
    }

    #[test]
    fn can_remove_middle() {
        let mut root = Root::<u64, AtomicU64>::new(0.into());
        root.insert(1, 1.into());
        let h = root.insert(2, 2.into()).handle();
        root.insert(3, 3.into());
        root.remove(&h);
    }

    #[test]
    fn can_collect_iter_mut() {
        let mut root = Root::<u64, AtomicU64>::new(0.into());
        root.insert(1, 1.into());
        root.insert(2, 2.into());
        root.insert(3, 3.into());
        root.iter_mut()
            .collect::<Vec<_>>()
            .into_iter()
            .for_each(|mut r| *r.owned_mut() *= *r.owned());
        assert_eq!(
            root.iter().map(|r| *r.owned()).collect::<Vec<_>>(),
            [1, 4, 9],
        );
    }

    #[test]
    fn can_linger() {
        let mut root = Root::<u64, AtomicU64>::new(0.into());
        let h = root.insert(1, 1.into()).handle();
        drop(root);
        drop(h);
    }
}
