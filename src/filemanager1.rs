//! `org.freedesktop.FileManager1`: the D-Bus interface browsers and other
//! programs use for "Show in folder" / "Open download folder".
//!
//! `folnix --file-manager-service` owns the name (normally started by
//! D-Bus activation) and opens each request by running `folnix`, which
//! hands it to the running instance if there is one.

use std::{env, fs, io, path::PathBuf, process::Command};

use gtk::{gio, gio::prelude::*, glib};

const NAME: &str = "org.freedesktop.FileManager1";
const OBJECT_PATH: &str = "/org/freedesktop/FileManager1";
const INTERFACE: &str = r#"<node>
  <interface name="org.freedesktop.FileManager1">
    <method name="ShowFolders">
      <arg type="as" direction="in"/><arg type="s" direction="in"/>
    </method>
    <method name="ShowItems">
      <arg type="as" direction="in"/><arg type="s" direction="in"/>
    </method>
    <method name="ShowItemProperties">
      <arg type="as" direction="in"/><arg type="s" direction="in"/>
    </method>
  </interface>
</node>"#;

/// The local folders to open for a request. `ShowFolders` names folders;
/// the other methods name items, so their parent folder is shown.
fn folders_for(method: &str, uris: &[String]) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    for uri in uris {
        // Only local files: anything else is ignored.
        let Ok((path, _)) = glib::filename_from_uri(uri) else {
            continue;
        };
        let folder = if method == "ShowFolders" {
            Some(path)
        } else {
            path.parent().map(PathBuf::from)
        };
        if let Some(folder) = folder {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

fn open(folders: Vec<PathBuf>) {
    // Never treat a file as a folder: `folnix <file>` would launch it.
    let folders: Vec<_> = folders.into_iter().filter(|path| path.is_dir()).collect();
    if folders.is_empty() {
        return;
    }
    let spawned = env::current_exe()
        .and_then(|exe| Command::new(exe).arg("--new-window").args(folders).spawn());
    match spawned {
        // Reap it; it lives on if it became the primary instance.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(error) => eprintln!("folnix: cannot open folder: {error}"),
    }
}

/// Serve the interface until another program takes the name over.
pub fn serve() -> Result<(), String> {
    let main_loop = glib::MainLoop::new(None, false);
    let quit = main_loop.clone();
    gio::bus_own_name(
        gio::BusType::Session,
        NAME,
        gio::BusNameOwnerFlags::REPLACE | gio::BusNameOwnerFlags::ALLOW_REPLACEMENT,
        move |connection, _| {
            // Parsed here: interface info cannot cross threads.
            let Some(interface) = gio::DBusNodeInfo::for_xml(INTERFACE)
                .ok()
                .and_then(|node| node.lookup_interface(NAME))
            else {
                eprintln!("folnix: invalid interface definition");
                return;
            };
            let registered = connection.register_object(
                OBJECT_PATH,
                &interface,
                |_, _, _, _, method, parameters, invocation| {
                    let Some((uris, _startup_id)) = parameters.get::<(Vec<String>, String)>()
                    else {
                        invocation
                            .return_error(gio::IOErrorEnum::InvalidArgument, "expected (as, s)");
                        return;
                    };
                    open(folders_for(method, &uris));
                    invocation.return_value(None);
                },
                |_, _, _, _, _| ().to_variant(),
                |_, _, _, _, _, _| false,
            );
            if let Err(error) = registered {
                eprintln!("folnix: cannot register {NAME}: {error}");
            }
        },
        |_, _| {},
        move |_, _| {
            eprintln!("folnix: {NAME} is unavailable or owned by another program");
            quit.quit();
        },
    );
    main_loop.run();
    Ok(())
}

/// Make Folnix this user's file manager, both for opening folders (MIME
/// default) and for "Show in folder" (D-Bus activation).
pub fn set_default() -> Result<String, String> {
    let exe = env::current_exe().map_err(|error| error.to_string())?;
    let data = glib::user_data_dir();
    let services = data.join("dbus-1/services");
    let service = services.join(format!("{NAME}.service"));
    let write = || -> io::Result<()> {
        fs::create_dir_all(&services)?;
        // A user service file takes priority over any system one.
        fs::write(
            &service,
            format!(
                "[D-BUS Service]\nName={NAME}\nExec=\"{}\" --file-manager-service\n",
                exe.display()
            ),
        )
    };
    write().map_err(|error| format!("cannot write {}: {error}", service.display()))?;
    let app = gio::DesktopAppInfo::new("folnix.desktop")
        .ok_or("folnix.desktop is not installed; install the package first")?;
    for mime in ["inode/directory", "application/x-directory"] {
        app.set_as_default_for_type(mime)
            .map_err(|error| format!("cannot set the default for {mime}: {error}"))?;
    }
    Ok(format!(
        "Folnix is now the default for folders.\nWrote {}\n\
         Log out and back in so programs pick up the change.",
        service.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_map_to_local_folders() {
        let uris = vec![
            "file:///home/u/Downloads/a%20file.zip".to_owned(),
            "file:///home/u/Downloads/b".to_owned(),
            "https://example.com/c".to_owned(),
        ];
        assert_eq!(
            folders_for("ShowItems", &uris),
            [PathBuf::from("/home/u/Downloads")]
        );
        assert_eq!(
            folders_for("ShowFolders", &uris[..1]),
            [PathBuf::from("/home/u/Downloads/a file.zip")]
        );
    }
}
