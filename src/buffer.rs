//! Buffer alinhado de cada thread. O alinhamento é exigido pela leitura sem cache do Windows.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// Atende discos com setor de 512 bytes e de 4 KB.
pub(crate) const PAGE: usize = 4096;

pub(crate) struct Buffer {
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: a memória pertence só a este valor, então pode mudar de thread junto com ele.
unsafe impl Send for Buffer {}

impl Buffer {
    /// `None` se faltar memória. `size` é arredondado para cima até um múltiplo de [`PAGE`].
    pub fn new(size: usize) -> Option<Buffer> {
        let layout = Layout::from_size_align(size.max(1).next_multiple_of(PAGE), PAGE).ok()?;
        // SAFETY: o tamanho nunca é zero.
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(Buffer { ptr, layout })
    }
}
impl Deref for Buffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: a memória foi alocada com este tamanho, já zerada, e só este valor a possui.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}
impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: como acima, e `&mut self` garante acesso exclusivo.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: mesmo ponteiro e mesmo layout da alocação.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) }
    }
}
