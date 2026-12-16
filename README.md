# Queries

Cliente Oracle de escritorio escrito en Rust (interfaz `egui`, acceso a Oracle con
ODPI-C mediante el crate `oracle`). Arranca en menos de un segundo, ocupa ~10 MB
y nunca bloquea la interfaz: cada entorno tiene su propio hilo de conexión.

## Funciones

| Función | Cómo |
|---|---|
| Conexión por **tnsnames.ora** | Ajustes → ruta del `tnsnames.ora` (soporta `IFILE`). Se detecta `TNS_ADMIN` / `ORACLE_HOME`. |
| **Entornos** (DEV, PRE, PRO…) | Entornos → Gestionar. Cada uno: alias TNS, usuario, color, auto-commit por defecto. |
| Cambio rápido de entorno | Desplegable en cada pestaña o **Alt+1…9**. Sin abrir espacios de trabajo nuevos. |
| Pestañas de scripts SQL | Ctrl+N / Ctrl+O / Ctrl+S / Ctrl+W. La sesión (incluido lo no guardado) se restaura al abrir. |
| Ejecutar | **Ctrl+Enter** sentencia bajo el cursor (o selección) · **Alt+X** script completo · ⏹ cancelar. |
| PL/SQL | Bloques `BEGIN…END;` / `CREATE PROCEDURE…` terminados en `/`. Errores de compilación de `USER_ERRORS`. DBMS_OUTPUT opcional. |
| Resultados | Varias pestañas de resultado por script, ordenar por columna, copiar celda (Ctrl+C) o todo (TSV). |
| **Exportar a Excel** | "Excel" (filas cargadas) o "Excel (todo)" (re-ejecuta la consulta completa en segundo plano). |
| **Editar datos** | En un `SELECT` simple de una tabla: doble clic/F2 para editar, ➕/➖ filas, "Establecer NULL". **Guardar** ejecuta los UPDATE/INSERT/DELETE (por ROWID) y luego **Commit** / **Rollback**. **Descartar** revierte en local. |
| **Auto-commit** | Botón por entorno. En modo manual se avisa de transacciones pendientes (también al cerrar). |
| Navegador de BD | Esquemas → tablas, vistas, paquetes… → columnas. Doble clic en tabla = `SELECT *`. Menú: Ver DDL, insertar nombre. |
| Carpeta de ficheros SQL | Panel lateral "Ficheros SQL" con filtro; ocultable con **Ctrl+B**. |
| **Buscar y reemplazar** | Ctrl+F / Ctrl+H, F3 / Shift+F3, distinguir mayúsculas, reemplazar todo. |
| **IA** | Panel ✨ (Ctrl+Shift+A): Claude, OpenAI, Gemini, Ollama local o cualquier API compatible con OpenAI. Explicar / Optimizar / Corregir error / pregunta libre; "Insertar SQL en el editor". |
| Ficha de tabla | **Ctrl+clic** sobre una tabla o vista (editor o árbol): columnas, claves, índices, triggers, referencias. |
| CLOB / BLOB | Visor de contenido completo (🔍 o doble clic): copiar, guardar, abrir en un editor externo configurable. |
| Exportar como SQL | Filas seleccionadas como INSERT / UPDATE / DELETE. |
| Límite de filas | Barra inferior: vacío = todas las filas. |
| Pestañas | Arrastrables para reordenarlas. Panel de resultados ocultable con **Ctrl+J**. |
| Tema claro / oscuro | Botón ☀/🌙 en la barra superior. |
| Codificación | Abre y guarda ficheros en UTF-8, UTF-8 con BOM o Windows-1252 (respeta la del fichero y los finales CRLF). |

## Ejecutable listo

En la sección **Releases** del repositorio están `queries-win32.exe` (cliente Oracle de 32 bits), `queries-win64.exe` (cliente Oracle de 64 bits) y `Queries-macos-arm64.zip` (Mac con Apple Silicon, con Oracle Instant Client para macOS ARM64). Lo compila GitHub Actions automáticamente: cada etiqueta `vX.Y.Z` que se sube publica una release con el exe. Copia ese único fichero a tu PC y ejecútalo: no necesita instalación.

## Compilar para Windows con Oracle de 32 bits

Un programa de 64 bits **no puede** cargar un `oci.dll` de 32 bits, así que hay que
compilar para `i686-pc-windows-msvc`:

1. Instala Rust desde <https://rustup.rs> y las *Build Tools for Visual Studio* (carga de trabajo "Desarrollo para el escritorio con C++").
2. En esta carpeta ejecuta `build-win32.bat` (o `cargo build --release --target i686-pc-windows-msvc`).
3. El ejecutable queda en `target\i686-pc-windows-msvc\release\queries.exe`. No necesita instalación ni el runtime de Visual C++.

Desde un Mac: `brew install mingw-w64` y luego `./build-win32-desde-mac.sh` (deja el resultado en `dist/queries.exe`).

Si el `oci.dll` de 32 bits no está en el `PATH`, indica su carpeta en **Ajustes → Cliente Oracle (32 bits)**
(por ejemplo `C:\oracle\instantclient_19_x_32` o `C:\oracle\product\11.2.0\client_1\bin`).

## Notas

- La configuración se guarda en `%APPDATA%\Queries\config.json` y la sesión en `session.json`.
  Las contraseñas y claves de IA que decidas guardar quedan en texto plano en ese fichero de tu usuario.
- La sesión Oracle usa `NLS_DATE_FORMAT='YYYY-MM-DD HH24:MI:SS'` y `NLS_NUMERIC_CHARACTERS='.,'`
  para que lo que ves en la tabla se pueda volver a escribir al editar.
- El auto-commit lo gestiona Queries (COMMIT tras cada DML), de modo que la edición de la tabla
  usa un SAVEPOINT y si una fila falla no se aplica ninguna.
- Pruebas: `cargo test` (separador de sentencias, detección de consultas editables, tnsnames).
