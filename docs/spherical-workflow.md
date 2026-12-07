# Spherical painting and the Camera Coverage Map

A how-to for paint and clean-up work on 2:1 latlong (equirectangular) plates in PhotoCraft VFX.

## Open the Spherical panel

Open **Window › Spherical**. The panel has two tabs:

- **View**: look around the panorama and paint on it undistorted.
- **Camera Coverage Map**: read a shot camera and mask or crop the latlong to what the shot sees.

The ordinary 2D canvas and Navigator behave as they always do. The latlong controls are only in this panel.

## View: paint on the sphere

1. Tick **Enable Spherical Projection** (or use the shortcut listed under **Shortcuts**).
2. Choose **Latlong** to see the whole panorama, or **Perspective** to look through a pinhole camera. Use **Fit** to show the whole latlong again.
3. Point the view by clicking or dragging on the small latlong map, or with Space-drag, middle-drag or the Hand tool. In Latlong a drag only turns the panorama (yaw); the map moves it up and down when zoomed in past the whole height; pitch and roll come from the sliders and the arrow keys. The wheel zooms (in Perspective it changes the field of view). Arrow keys turn 2° at a time (Shift 10°, Alt 0.5°). **Reset** (or **Home**) puts the view back as it opened: level, looking ahead, the whole latlong fitted.
4. Paint with the **Brush**, **Eraser** or **Clone Stamp**. Strokes are drawn in the view, so they look undistorted, and then written back onto the latlong at full resolution, across the seam and over the poles.
   - **Clone Stamp:** Alt-click to set the source *direction*. The clone is a rotation of the sphere, so the source stays undistorted wherever you paint.
   - **Pen:** pressure, the barrel button and the side-button shortcuts work as on the flat canvas.
   - **Exposure:** the stroke preview follows the view exposure and gamma of 32-bit documents.
5. Each stroke is one History step. A big stroke on a 16K plate is written in the background, and its preview stays up until it lands.

Paint on a separate layer when you can, so a fix stays easy to adjust or mask.

## Camera Coverage Map: what does the shot see?

### Import the camera

Click **Import Camera…** and choose one of these files:

- **Alembic (.abc):** the camera exported from Nuke (WriteGeo) or another app. Animated transforms and focal length are read.
- **FBX (.fbx):** a binary FBX camera from Nuke, Maya, Blender, 3ds Max or Unreal. Its animated transform (parents included) and focal length are read, sampled once per frame; the dialog starts from the file's frame rate and up axis. Text (ASCII) FBX files aren't read: save as binary.
- **.chan:** Nuke's per-frame translate, rotate and field-of-view text format.

The **Import Camera** dialog then asks for these settings:

| Setting | Default | Notes |
|---|---|---|
| Camera | first camera | For files with more than one camera. |
| Frame Rate | the file's | Converts Alembic times to frame numbers. |
| Scene Up Axis | Y (Nuke) | Choose Z for Z-up scenes (Maya, Blender, Houdini). |
| Rotation Order | ZXY (Nuke) | Used for .chan rotations. |
| Vertical FOV | from the file | Asked for only when the file has no lens. |
| Latlong Orientation | Flip on | **Yaw Offset** and **Flip** match the latlong to the scene. Flip is on by default: Nuke's Sphere shows the latlong mirrored from inside. |

You can reopen the dialog later with **Import Settings…**.

### Tune the coverage

- **Plate:** pick a common format (16:9, 1.85, DCI 1.90, 2.39 Scope and more), or set **Plate Aspect** to the shot's width ÷ height. Nuke frames by the horizontal aperture and the format, so match the plate.
- **Overscan:** extra plate added on every side of the frame.
- **Soft Edge:** how far past the frame the mask fades out.
- **Show Camera Path:** draws each frame's outline and the camera's path on the map.
- **Flip:** mirrors left and right (on by default, for a latlong on Nuke's Sphere; also in the Import Camera dialog). Turn it off for a scene that maps the latlong unmirrored.
- The View tab's map shows the camera paths and the mask preview too.
- **Preview Mask:** shades on the map what the shot doesn't see, updating as you change the settings, before you create the mask.
- **Frame** (slider, ◀ ▶) and **Look Through Camera:** pick a frame and its outline is drawn in blue on the map. Turning Look Through Camera on switches the main window to a spherical Perspective view (turning spherical projection on if it was off) that follows the camera as you scrub: where it points, with its field of view. Turning it off goes back to the Latlong view. It isn't available while cropped. As in Blender's camera view, zooming is fine and a drag in the canvas (Hand, Space or middle drag) turns Look Through Camera off; the arrow keys, Home and the map don't take the view off the camera. **Lock Camera View** stops a drag from turning the view at all, so you can't knock it off the camera by accident; the wheel still zooms. The view turns with the camera's roll too (back to level when Look Through ends). With **Flip** on, the view is shown mirrored left to right while looking through, as Nuke's Sphere shows the latlong from inside, so it matches the shot's plate; painting in it lands in the right place on the latlong.
- **Resolution Gate:** while looking through, the main view pulls back a little and shows the plate's frame at its aspect, dimmed outside (the slider sets how dark), with the overscan dashed and the aspect and frame number in the corner. It stays while you scrub frames and paint, until a drag in the canvas ends Look Through. Zooming keeps the gate, and the next frames keep your zoom. Untick Resolution Gate for the camera's own framing without it.

The panel reports how much of the sphere the shot sees, and how far the camera travels.

### Mask or crop

- **Create Coverage Mask** adds a soft layer mask to the active layer, at the document's bit depth. Everything the camera never sees fades out.
- **Crop to Coverage** crops the canvas to the seen region and turns the coverage mask off. It also turns Spherical Projection off, since the cropped canvas isn't a latlong; the View tab's switch stays off until you uncrop. The crop is non-destructive: pixels outside it are kept.
- **Uncrop to Latlong** takes the canvas back to the full latlong.
- **Copy Nuke Uncrop Nodes** (shown while cropped) copies a Position and Crop pair (reformat on). Paste it into Nuke after reading the cropped render to put it back in its place on the full latlong.

A typical loop:

1. Import the shot camera.
2. Crop to Coverage.
3. Paint only what the shot sees.
4. Export the cropped render.
5. In Nuke, paste the uncrop nodes.

### Several shots of one environment

By default the tab works with one camera. To cover an environment filmed in several shots, click **Add Shot…** next to the camera's name and import the next shot's camera. The tab then lists the shots, each with its own colour on the map:

- Click a shot to select it: the plate settings, the Frame slider and Look Through Camera are for the selected shot. **Import Camera…** replaces its camera.
- The tick puts a shot in the mask and the crop; × removes it. Down to one shot, the tab is back to the single camera.
- **Mask:** **All Shots** (seen by any ticked shot), **Overlap** (brightest where most shots look: the areas a fix must hold for several shots) or **Selected Shot**.
- **Crop to Coverage** with All Shots crops round every ticked shot. Shots looking in different directions leave a gap nobody sees inside that crop, and the tab says how much; then crop one shot at a time instead (Mask: Selected Shot, then Uncrop and select the next). The crop is non-destructive, so painting carries over.
- The latlong orientation (Yaw Offset, Flip) and Soft Edge are shared by all shots.
- When the shots' cameras were filmed far apart, the tab says how far: one latlong is exact only for shots filmed from about one place.

## Tips and limits

- Coverage is worked out from the camera's direction only: translation moves the camera but does not change which way it looks. This is right for a latlong shot from a single place.
- A `.pcraft` file keeps the setup: the shot cameras (a `.chan`'s text, an Alembic or FBX camera's frames), their plates, the shared settings, the crop (so Uncrop and the Nuke nodes still work) and the spherical view. Reopening the file brings them back. The Alembic or FBX file itself isn't kept: to read it at another frame rate, import it again. Other formats (PSD, EXR, …) don't keep the setup.
