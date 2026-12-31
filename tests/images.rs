// Compares renders to the pictures in tests/images. To run these, or to save new
// pictures after changing how models look:
//
//     cargo test --test images -- --ignored
//     UPDATE_IMAGES=1 cargo test --test images -- --ignored

use std::{env, path::Path, process::Command};

// Renderers round differently, and disagree on a few pixels along edges
const MAX_DIFFERENCE: u8 = 2;
const MAX_DIFFERENT_PIXELS: f64 = 0.001;

fn check(name: &str, (width, height): (u32, u32), args: &[&str]) {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let expected = tests.join(format!("images/{name}.png"));
    let update = env::var_os("UPDATE_IMAGES").is_some();
    let actual = if update {
        expected.clone()
    } else {
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.png"))
    };

    let output = Command::new(env!("CARGO_BIN_EXE_dcat"))
        .current_dir(tests.join("fixtures"))
        .args(args)
        .args(["--no-config", "-W", &width.to_string()])
        .args(["-H", &height.to_string(), "--image"])
        .arg(&actual)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if update {
        return;
    }

    let open = |path: &Path| image::open(path).unwrap().to_rgb8();
    let (expected_pixels, actual_pixels) = (open(&expected), open(&actual));
    assert_eq!(expected_pixels.dimensions(), actual_pixels.dimensions());
    let different = expected_pixels
        .pixels()
        .zip(actual_pixels.pixels())
        .filter(|(a, b)| (0..3).any(|i| a[i].abs_diff(b[i]) > MAX_DIFFERENCE))
        .count();
    let share = different as f64 / f64::from(width * height);
    assert!(
        share <= MAX_DIFFERENT_PIXELS,
        "{:.1}% of the picture changed. Compare {} to {}",
        share * 100.0,
        actual.display(),
        expected.display()
    );
}

const COW: &str = "spot/spot_triangulated.obj";
const COW_TEXTURE: &str = "spot/spot_texture.png";

#[test]
#[ignore = "needs a GPU or software renderer"]
fn textured() {
    check("textured", (256, 256), &[COW, "-t", COW_TEXTURE]);
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn untextured() {
    check("untextured", (256, 256), &[COW]);
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn unlit() {
    let args = [COW, "-t", COW_TEXTURE, "--no-lighting"];
    check("unlit", (256, 256), &args);
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn transparent() {
    check("transparent", (256, 256), &["obj/transparency.obj"]);
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn animated() {
    check(
        "animated",
        (256, 256),
        &["character/character_animated.fbx"],
    );
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn vertex_colors() {
    check("vertex_colors", (256, 256), &["colored/cube.ply"]);
}

#[test]
#[ignore = "needs a GPU or software renderer"]
fn narrow_window() {
    check("narrow_window", (100, 300), &[COW, "-t", COW_TEXTURE]);
}

// Two octahedra without normals, one of them mirrored
#[test]
#[ignore = "needs a GPU or software renderer"]
fn flat() {
    check("flat", (256, 256), &["gltf/flat.gltf"]);
}
