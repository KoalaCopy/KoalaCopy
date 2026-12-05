use koalacopy_vfs::ScannedFileEntry;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraSignature {
    pub vendor: String,
    pub system_hint: String,
}

/// Inspects scanned card paths to identify cinema/mirrorless/action camera folder structures.
pub fn detect_camera_card(files: &[ScannedFileEntry]) -> Option<CameraSignature> {
    for f in files {
        let upper = f.rel_path.to_ascii_uppercase();
        if upper.starts_with("PRIVATE/M4ROOT/") || upper.contains("SONYROOT") || upper.ends_with(".ARW") {
            return Some(CameraSignature {
                vendor: "Sony".to_string(),
                system_hint: "Sony Alpha / FX Cinema (XAVC / ARW)".to_string(),
            });
        }
        if upper.ends_with(".NEF") {
            return Some(CameraSignature {
                vendor: "Nikon".to_string(),
                system_hint: "Nikon Z / FX RAW (.NEF)".to_string(),
            });
        }
        if upper.ends_with(".RAF") {
            return Some(CameraSignature {
                vendor: "Fujifilm".to_string(),
                system_hint: "Fujifilm X / GFX RAW (.RAF)".to_string(),
            });
        }
        if upper.ends_with(".R3D") || upper.contains(".RDC/") {
            return Some(CameraSignature {
                vendor: "RED".to_string(),
                system_hint: "RED R3D RAW".to_string(),
            });
        }
        if upper.ends_with(".ARI") || upper.ends_with(".MXF") && upper.contains("ARRI") {
            return Some(CameraSignature {
                vendor: "ARRI".to_string(),
                system_hint: "ARRI Alexa / ARRIRAW / ProRes".to_string(),
            });
        }
        if upper.ends_with(".BRAW") {
            return Some(CameraSignature {
                vendor: "Blackmagic".to_string(),
                system_hint: "Blackmagic RAW (.braw)".to_string(),
            });
        }
        if upper.ends_with(".CRM") || upper.ends_with(".CR3") || upper.ends_with(".CR2") || upper.contains("CANONMSC") {
            return Some(CameraSignature {
                vendor: "Canon".to_string(),
                system_hint: "Canon Cinema EOS / XF / EOS".to_string(),
            });
        }
        if upper.ends_with(".INSV") || upper.ends_with(".INSP") {
            return Some(CameraSignature {
                vendor: "Insta360".to_string(),
                system_hint: "Insta360 Panoramic Media".to_string(),
            });
        }
        if upper.contains("DJI_") || upper.starts_with("DCIM/DJI") {
            return Some(CameraSignature {
                vendor: "DJI".to_string(),
                system_hint: "DJI Mavic / Inspire / Osmo / Ronin".to_string(),
            });
        }
    }

    if files
        .iter()
        .any(|f| f.rel_path.to_ascii_uppercase().starts_with("DCIM/"))
    {
        return Some(CameraSignature {
            vendor: "Generic DCIM".to_string(),
            system_hint: "Standard Camera DCIM Card".to_string(),
        });
    }

    None
}
