//! Control de los procesos del proveedor: prioridad baja, sin ventana y, en Windows, un Job Object
//! que agrupa al proveedor y a todo lo que lance para poder matarlo de una vez.

use std::process::{Child, Command};

/// Prioridad por debajo de lo normal y sin ventana de consola: el escriba trabaja de fondo.
pub(super) fn aplicar_prioridad_sin_ventana(comando: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        comando.creation_flags(0x0000_4000 | 0x0800_0000);
    }
    #[cfg(not(windows))]
    let _ = comando;
}

/// Mata al proveedor y a sus descendientes: primero el grupo (si lo hay) y, como respaldo,
/// `taskkill /T /F`, que recorre el árbol de procesos de ese instante.
pub(super) fn matar_arbol(hijo: &mut Child, grupo: Option<&GrupoProcesos>) {
    if let Some(grupo) = grupo {
        grupo.terminar();
    }
    #[cfg(windows)]
    {
        use std::process::Stdio;

        let mut taskkill = Command::new("taskkill");
        taskkill
            .args(["/T", "/F", "/PID"])
            .arg(hijo.id().to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        aplicar_prioridad_sin_ventana(&mut taskkill);
        let _ = taskkill.status();
    }
    let _ = hijo.kill();
    let _ = hijo.wait();
}

#[cfg(windows)]
pub(super) use windows::{GrupoProcesos, proceso_vivo};

/// Sin Job Objects fuera de Windows: solo queda el respaldo de `matar_arbol`.
#[cfg(not(windows))]
pub(super) struct GrupoProcesos;

#[cfg(not(windows))]
pub(super) fn proceso_vivo(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let proc = std::path::Path::new("/proc");
    proc.is_dir() && proc.join(pid.to_string()).exists()
}

#[cfg(not(windows))]
impl GrupoProcesos {
    pub(super) fn con(_hijo: &Child) -> Option<GrupoProcesos> {
        None
    }

    pub(super) fn terminar(&self) {}
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE, STILL_ACTIVE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// `true` si el proceso con `pid` sigue vivo en el sistema. En Windows los PIDs de procesos de
    /// usuario son múltiplos de 4 mayores que 4 (`OpenProcess` ignora los 2 bits bajos, así que
    /// `pid = 7` abriría el proceso `System` con PID 4). Si `OpenProcess` devuelve
    /// `ERROR_ACCESS_DENIED`, el proceso existe bajo otro usuario o nivel de privilegio.
    pub(in crate::escriba) fn proceso_vivo(pid: u32) -> bool {
        if pid <= 4 || !pid.is_multiple_of(4) {
            return false;
        }
        // SAFETY: `OpenProcess`, `GetProcessId`, `GetExitCodeProcess` y `CloseHandle` operan
        // sobre handles propios y un puntero de salida válido en pila.
        unsafe {
            let asa = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if asa.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let mut codigo: u32 = 0;
            let mismo_pid = GetProcessId(asa) == pid;
            let ok = GetExitCodeProcess(asa, &raw mut codigo);
            CloseHandle(asa);
            mismo_pid && ok != 0 && codigo == STILL_ACTIVE as u32
        }
    }

    /// Job Object de Windows con `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: todo proceso que cree el
    /// proveedor entra en el grupo, y cerrar el handle (al soltar el valor, o si Alejandría
    /// muere) mata a los que sigan vivos.
    pub(in crate::escriba) struct GrupoProcesos {
        asa: HANDLE,
    }

    impl GrupoProcesos {
        /// Mete al proveedor en un grupo nuevo. Si no se puede (por ejemplo, el proceso ya está en
        /// un job que no admite anidar) lo anota y devuelve `None`: queda `taskkill` como hasta
        /// ahora.
        ///
        /// Hay una ventana de carrera entre `spawn` y la asignación: un proceso que el hijo cree
        /// en ese instante nacería fuera del grupo. Para eso el hijo tendría que lanzar otro
        /// proceso en los microsegundos que tarda esta llamada, y `cmd.exe`, `powershell` o `node`
        /// tardan milisegundos en arrancar; si aun así ocurriera, `taskkill /T` es el respaldo.
        /// No se usa `CREATE_SUSPENDED` para cerrarla: `std::process::Child` no da acceso al hilo
        /// principal para reanudarlo.
        pub(in crate::escriba) fn con(hijo: &Child) -> Option<GrupoProcesos> {
            match Self::crear_con(hijo) {
                Ok(grupo) => Some(grupo),
                Err(error) => {
                    tracing::warn!(
                        "No se pudo asignar el proveedor a un Job Object; solo se usará taskkill: {error}"
                    );
                    None
                }
            }
        }

        fn crear_con(hijo: &Child) -> io::Result<GrupoProcesos> {
            // SAFETY: son llamadas a la API de Windows con punteros válidos durante la llamada:
            // `limites` vive hasta después de `SetInformationJobObject` y el handle del hijo
            // pertenece a `hijo`, que sigue vivo. `grupo` cierra el handle del job si algo falla.
            unsafe {
                let asa = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if asa.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let grupo = GrupoProcesos { asa };
                let mut limites = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limites.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configurado = SetInformationJobObject(
                    asa,
                    JobObjectExtendedLimitInformation,
                    (&raw const limites).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if configurado == 0 {
                    return Err(io::Error::last_os_error());
                }
                if AssignProcessToJobObject(asa, hijo.as_raw_handle()) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(grupo)
            }
        }

        /// Termina de inmediato todos los procesos del grupo.
        pub(in crate::escriba) fn terminar(&self) {
            // SAFETY: `asa` es un handle de job válido mientras `self` exista.
            unsafe {
                TerminateJobObject(self.asa, 1);
            }
        }
    }

    impl Drop for GrupoProcesos {
        fn drop(&mut self) {
            // SAFETY: `asa` es un handle que este valor posee y no se usa después. Con
            // `KILL_ON_JOB_CLOSE`, cerrarlo mata a los procesos que sigan en el grupo.
            unsafe {
                CloseHandle(self.asa);
            }
        }
    }
}
