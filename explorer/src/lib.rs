//! Extensão do Explorer: leva para o BeCopy o que a pessoa cola, arrasta ou escolhe no botão direito.
//!
//! Usa o ponto oficial de "arrastar e soltar" (DragDropHandlers), que também atende o Colar. Ao
//! tornar o nosso item o padrão do menu, o Explorer chama o BeCopy em vez da cópia dele.
//!
//! O código roda dentro do Explorer. Por isso é curto, não cria threads, nunca deixa um pânico
//! escapar e, na dúvida, não assume nada: a cópia do Windows segue normalmente.
#![cfg(windows)]

mod menu;

use menu::Extension;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, S_FALSE,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

/// O mesmo valor de `becopy::explorer::CLSID`.
const CLSID: GUID = GUID::from_u128(0x5c0b6a1e_8f43_4d27_9b1c_6e2a70d3f958);

/// Roda `f` sem deixar um pânico chegar ao Explorer.
fn guarded<T>(otherwise: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(otherwise)
}

#[implement(IClassFactory)]
struct Factory;
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, id: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        guarded(Err(E_FAIL.into()), || {
            let e: IUnknown = Extension::default().into();
            // SAFETY: quem chama passa ponteiros válidos, como o COM exige.
            unsafe { e.query(id, out) }.ok()
        })
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Entrada do COM.
///
/// # Safety
/// Os ponteiros precisam ser válidos. Quem chama é o COM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    id: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || id.is_null() || out.is_null() {
        return E_POINTER;
    }
    // SAFETY: ponteiros conferidos acima.
    unsafe {
        *out = std::ptr::null_mut();
        if *class != CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        guarded(E_FAIL, || IUnknown::from(Factory).query(id, out))
    }
}
/// A DLL fica carregada até o Explorer fechar. É uma cópia só dele, então não atrapalha atualizações.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_class_id_in_the_registry() {
        assert_eq!(format!("{{{:?}}}", super::CLSID), becopy::explorer::CLSID);
    }
}
