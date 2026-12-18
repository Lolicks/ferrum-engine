//! Ferrum scene editor GUI shell (example app, Level 3).
//!
//! A thin egui front-end over `ferrum_core::editor`: every edit goes
//! through `EditorSession` commands, so undo/redo, dirty tracking and
//! play snapshots behave exactly as in the tested core model. The
//! viewport is a 2D scatter of node translations (clickable); a real
//! 3D viewport would consume `pick_in_world`/render graphs from a game
//! view and plug into the same session.
//!
//! Run: cargo run --manifest-path examples/editor-gui/Cargo.toml
//! Save/Load use the `ferrum-scene 1` text document format.

use ferrum_core::editor::{EditorSession, NodeInfo, SceneDocument};
use ferrum_core::math::{Quat, Vec3};

#[derive(Debug, Clone, Copy, PartialEq)]
enum TopAction {
    AddRoot,
    AddChild,
    Duplicate,
    RemoveSubtree,
    Undo,
    Redo,
    TogglePlay,
    Save,
    Load,
}

struct EditorApp {
    session: EditorSession,
    editing_name: String,
    editing_for: Option<u32>,
    save_path: String,
}

impl EditorApp {
    fn new() -> Self {
        let mut session = EditorSession::new();
        let world = session.add_node(None, "World").expect("root");
        let hero = session.add_node(Some(world), "Hero").expect("hero");
        let _crate = session.add_node(Some(world), "Crate").expect("crate node");
        session.set_transform(world, Vec3::new(0.0, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE);
        session.set_transform(hero, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY, Vec3::ONE);
        session.set_transform(_crate, Vec3::new(2.0, 0.5, 0.0), Quat::IDENTITY, Vec3::ONE);
        session.mark_saved();
        session.select(Some(hero));
        Self {
            session,
            editing_name: "Hero".to_string(),
            editing_for: Some(hero),
            save_path: "scene.ferrscene.txt".to_string(),
        }
    }

    fn select(&mut self, id: Option<u32>) {
        self.session.select(id);
        self.editing_for = id;
        self.editing_name = id
            .and_then(|i| self.session.document().node(i))
            .map(|n| n.name.clone())
            .unwrap_or_default();
    }

    fn selected(&self) -> Option<u32> {
        self.session.selection().first().copied()
    }

    fn on_top_action(&mut self, action: TopAction) {
        match action {
            TopAction::AddRoot => {
                if let Some(id) = self.session.add_node(None, "Node") {
                    self.select(Some(id));
                }
            }
            TopAction::AddChild => {
                let parent = self.selected();
                if let Some(id) = self.session.add_node(parent, "Node") {
                    self.select(Some(id));
                }
            }
            TopAction::Duplicate => {
                if let Some(id) = self
                    .selected()
                    .and_then(|s| self.session.duplicate_subtree(s))
                {
                    self.select(Some(id));
                }
            }
            TopAction::RemoveSubtree => {
                if let Some(id) = self.selected() {
                    if self.session.remove_subtree(id) {
                        self.select(None);
                    }
                }
            }
            TopAction::Undo => {
                self.session.undo();
            }
            TopAction::Redo => {
                self.session.redo();
            }
            TopAction::TogglePlay => {
                if self.session.is_playing() {
                    self.session.exit_play(true);
                } else {
                    self.session.enter_play();
                }
            }
            TopAction::Save => {
                let text = self.session.document().to_text();
                if std::fs::write(&self.save_path, text).is_ok() {
                    self.session.mark_saved();
                }
            }
            TopAction::Load => {
                if let Ok(text) = std::fs::read_to_string(&self.save_path) {
                    if let Ok(doc) = SceneDocument::from_text(&text) {
                        self.session.load_document(doc);
                        self.select(None);
                    }
                }
            }
        }
    }
}

impl EditorApp {
    fn update(&mut self, ctx: &egui::Context) {
        // --- Top toolbar --------------------------------------------------
        let mut top_action: Option<TopAction> = None;
        let dirty = self.session.is_dirty();
        let playing = self.session.is_playing();
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("+ Root").clicked() {
                    top_action = Some(TopAction::AddRoot);
                }
                if ui.button("+ Child").clicked() {
                    top_action = Some(TopAction::AddChild);
                }
                if ui.button("Duplicate").clicked() {
                    top_action = Some(TopAction::Duplicate);
                }
                if ui.button("Remove subtree").clicked() {
                    top_action = Some(TopAction::RemoveSubtree);
                }
                ui.separator();
                if ui.button("Undo").clicked() {
                    top_action = Some(TopAction::Undo);
                }
                if ui.button("Redo").clicked() {
                    top_action = Some(TopAction::Redo);
                }
                ui.separator();
                let play_label = if playing { "Stop (restore)" } else { "Play" };
                if ui.button(play_label).clicked() {
                    top_action = Some(TopAction::TogglePlay);
                }
                ui.separator();
                ui.label("file:");
                ui.text_edit_singleline(&mut self.save_path);
                if ui.button("Save").clicked() {
                    top_action = Some(TopAction::Save);
                }
                if ui.button("Load").clicked() {
                    top_action = Some(TopAction::Load);
                }
                if dirty {
                    ui.label(egui::RichText::new("*modified").color(egui::Color32::GOLD));
                }
                if playing {
                    ui.label(egui::RichText::new("PLAYING").color(egui::Color32::LIGHT_GREEN));
                }
            });
        });
        if let Some(action) = top_action {
            self.on_top_action(action);
        }

        // --- Left: scene tree ---------------------------------------------
        let tree_rows: Vec<NodeInfo> = self
            .session
            .document()
            .display_order()
            .iter()
            .filter_map(|id| self.session.document().inspect(*id))
            .collect();
        let selected_id = self.selected();
        let mut clicked_tree: Option<u32> = None;
        egui::SidePanel::left("scene-tree")
            .default_width(220.0)
            .show(ctx, |ui| {
                ui.heading("Scene");
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for info in &tree_rows {
                        ui.horizontal(|ui| {
                            ui.add_space(info.depth as f32 * 16.0);
                            let label = if info.visible {
                                info.name.clone()
                            } else {
                                format!("{} (hidden)", info.name)
                            };
                            if ui
                                .selectable_label(selected_id == Some(info.id), label)
                                .clicked()
                            {
                                clicked_tree = Some(info.id);
                            }
                        });
                    }
                });
            });
        if let Some(id) = clicked_tree {
            self.select(Some(id));
        }

        // --- Right: inspector ---------------------------------------------
        let info = self
            .selected()
            .and_then(|id| self.session.document().inspect(id));
        let mut new_name: Option<String> = None;
        let mut new_translation: Option<Vec3> = None;
        let mut new_scale: Option<Vec3> = None;
        let mut new_visible: Option<bool> = None;
        let mut make_root = false;
        egui::SidePanel::right("inspector")
            .default_width(260.0)
            .show(ctx, |ui| {
                ui.heading("Inspector");
                let Some(info) = &info else {
                    ui.label("Nothing selected — click a node in the tree or viewport.");
                    return;
                };
                ui.label(format!("id: {}", info.id));
                ui.label(format!("path: {}", info.path));
                ui.label(format!(
                    "depth: {}  children: {}",
                    info.depth, info.child_count
                ));
                ui.separator();
                ui.label("Name");
                let name_response = ui.text_edit_singleline(&mut self.editing_name);
                if name_response.lost_focus() && self.editing_for == Some(info.id) {
                    new_name = Some(self.editing_name.clone());
                }
                let mut tr = info.translation;
                let mut sc = info.scale;
                ui.label("Translation");
                let mut tr_changed = false;
                ui.horizontal(|ui| {
                    tr_changed |= ui.add(egui::DragValue::new(&mut tr.x).speed(0.1)).changed();
                    tr_changed |= ui.add(egui::DragValue::new(&mut tr.y).speed(0.1)).changed();
                    tr_changed |= ui.add(egui::DragValue::new(&mut tr.z).speed(0.1)).changed();
                });
                if tr_changed {
                    new_translation = Some(tr);
                }
                ui.label("Scale");
                let mut sc_changed = false;
                ui.horizontal(|ui| {
                    sc_changed |= ui
                        .add(egui::DragValue::new(&mut sc.x).speed(0.05))
                        .changed();
                    sc_changed |= ui
                        .add(egui::DragValue::new(&mut sc.y).speed(0.05))
                        .changed();
                    sc_changed |= ui
                        .add(egui::DragValue::new(&mut sc.z).speed(0.05))
                        .changed();
                });
                if sc_changed {
                    new_scale = Some(sc);
                }
                let mut vis = info.visible;
                if ui.checkbox(&mut vis, "Visible").changed() {
                    new_visible = Some(vis);
                }
                if info.parent.is_some() && ui.button("Make root").clicked() {
                    make_root = true;
                }
            });
        if let Some(id) = self.selected() {
            if let Some(name) = new_name {
                self.session.rename(id, name);
            }
            if new_translation.is_some() || new_scale.is_some() {
                if let Some(current) = self.session.document().node(id).cloned() {
                    self.session.set_transform(
                        id,
                        new_translation.unwrap_or(current.translation),
                        current.rotation,
                        new_scale.unwrap_or(current.scale),
                    );
                }
            }
            if let Some(vis) = new_visible {
                self.session.set_visible(id, vis);
            }
            if make_root {
                self.session.set_parent(id, None);
            }
        }

        // --- Center: 2D scatter viewport ------------------------------------
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Viewport (node translations, XY) — click a node to select");
            let (rect, _response) =
                ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 8.0, egui::Color32::from_rgb(24, 26, 32));
            let center = rect.center();
            let nodes: Vec<(u32, String, Vec3)> = self
                .session
                .document()
                .nodes
                .iter()
                .map(|n| (n.id, n.name.clone(), n.translation))
                .collect();
            let selected_id = self.selected();
            let mut clicked_node: Option<u32> = None;
            for (id, name, translation) in &nodes {
                let pos = center + egui::vec2(translation.x * 32.0, -translation.y * 32.0);
                let hit = egui::Rect::from_center_size(pos, egui::vec2(28.0, 28.0));
                let resp = ui.interact(
                    hit,
                    ui.make_persistent_id(format!("node-{id}")),
                    egui::Sense::click(),
                );
                if resp.clicked() {
                    clicked_node = Some(*id);
                }
                let color = if selected_id == Some(*id) {
                    egui::Color32::GOLD
                } else {
                    egui::Color32::LIGHT_BLUE
                };
                painter.circle_filled(pos, 10.0, color);
                painter.text(
                    pos + egui::vec2(14.0, -6.0),
                    egui::Align2::LEFT_CENTER,
                    name,
                    egui::FontId::default(),
                    egui::Color32::WHITE,
                );
            }
            if let Some(id) = clicked_node {
                self.select(Some(id));
            } else if resp_clicked_empty(rect, ui) {
                self.select(None);
            }
        });
    }
}

fn resp_clicked_empty(rect: egui::Rect, ui: &egui::Ui) -> bool {
    ui.interact(
        rect,
        ui.make_persistent_id("viewport-bg"),
        egui::Sense::click(),
    )
    .clicked()
}

use egui_directx11::{Renderer, split_output};
use windows::Win32::{Foundation::{HMODULE, HWND}, Graphics::{
    Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0},
    Direct3D11::*, Dxgi::{Common::*, *},
}};
use windows::core::{BOOL, Result as DxResult};
use winit::{application::ApplicationHandler, event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop}, window::{Window, WindowId},
    raw_window_handle::{HasWindowHandle, RawWindowHandle}};

struct Graphics {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain,
    renderer: Renderer,
    size: (u32,u32),
}

impl Graphics {
    fn new(window:&Window) -> DxResult<Self> {
        let RawWindowHandle::Win32(handle) = window.window_handle().unwrap().as_raw() else { unreachable!() };
        let size=window.inner_size();
        let (mut dev,mut ctx,mut swap)=(None,None,None);
        // The window outlives the swap chain. Use the same SM4 device profile as Ferrum scenes.
        unsafe {
            D3D11CreateDevice(None,D3D_DRIVER_TYPE_HARDWARE,HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),Some(&[D3D_FEATURE_LEVEL_10_0]),D3D11_SDK_VERSION,
                Some(&mut dev),None,Some(&mut ctx))?;
            let dev=dev.unwrap();
            let factory: IDXGIFactory1=CreateDXGIFactory1()?;
            let desc=DXGI_SWAP_CHAIN_DESC {
                BufferDesc:DXGI_MODE_DESC{Width:size.width,Height:size.height,Format:DXGI_FORMAT_R8G8B8A8_UNORM,..Default::default()},
                SampleDesc:DXGI_SAMPLE_DESC{Count:1,Quality:0},
                BufferUsage:DXGI_USAGE_RENDER_TARGET_OUTPUT,BufferCount:2,
                OutputWindow:HWND(handle.hwnd.get() as *mut _),Windowed:BOOL(1),
                SwapEffect:DXGI_SWAP_EFFECT_DISCARD,..Default::default()
            };
            factory.CreateSwapChain(&dev,&desc,&mut swap).ok()?;
            let renderer=Renderer::new(&dev)?;
            Ok(Self{dev,ctx:ctx.unwrap(),swap:swap.unwrap(),renderer,size:size.into()})
        }
    }

    fn draw(&mut self,window:&Window,gui:&egui::Context,output:egui_directx11::RendererOutput)->DxResult<()> {
        let size=window.inner_size();
        unsafe {
            if self.size!=(size.width,size.height) {
                self.ctx.ClearState();
                self.swap.ResizeBuffers(2,size.width,size.height,DXGI_FORMAT_UNKNOWN,DXGI_SWAP_CHAIN_FLAG(0))?;
                self.size=size.into();
            }
            let target:ID3D11Texture2D=self.swap.GetBuffer(0)?;
            let mut view=None;
            self.dev.CreateRenderTargetView(&target,None,Some(&mut view))?;
            let view=view.unwrap();
            self.ctx.ClearRenderTargetView(&view,&[0.04,0.04,0.04,1.]);
            self.renderer.render(&self.ctx,&view,gui,output,window.scale_factor() as f32)?;
            self.ctx.OMSetRenderTargets(None,None);
            self.swap.Present(1,DXGI_PRESENT(0)).ok()
        }
    }
}

struct Desktop {
    graphics: Option<Graphics>,
    input: Option<egui_winit::State>,
    window: Option<Window>,
    gui: egui::Context,
    editor: EditorApp,
    first: bool,
}

impl ApplicationHandler for Desktop {
    fn resumed(&mut self,events:&ActiveEventLoop) {
        if self.window.is_some(){return;}
        let window=events.create_window(Window::default_attributes().with_title("Ferrum Editor | DX11")
            .with_inner_size(winit::dpi::LogicalSize::new(1080.,660.))).unwrap();
        self.graphics=Some(Graphics::new(&window).expect("DX11 initialization"));
        self.input=Some(egui_winit::State::new(self.gui.clone(),egui::ViewportId::ROOT,&window,None,None,None));
        window.request_redraw();
        self.window=Some(window);
    }
    fn window_event(&mut self,events:&ActiveEventLoop,_:WindowId,event:WindowEvent) {
        let (Some(window),Some(input))=(&self.window,&mut self.input) else{return};
        let response=input.on_window_event(window,&event);
        if response.repaint {window.request_redraw();}
        match event {
            WindowEvent::CloseRequested=>events.exit(),
            WindowEvent::RedrawRequested=>{
                let size=window.inner_size();
                if size.width==0||size.height==0{return;}
                let raw=input.take_egui_input(window);
                let full=self.gui.run(raw,|ctx|self.editor.update(ctx));
                let (output,platform,views)=split_output(full);
                input.handle_platform_output(window,platform);
                self.graphics.as_mut().unwrap().draw(window,&self.gui,output).expect("DX11 frame");
                if self.first {eprintln!("DX11 hardware FL10_0: first frame presented");self.first=false;}
                if let Some(root)=views.get(&egui::ViewportId::ROOT){
                    if root.repaint_delay.is_zero(){window.request_redraw();}
                    else if let Some(deadline)=std::time::Instant::now().checked_add(root.repaint_delay){
                        events.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
                    } else {events.set_control_flow(winit::event_loop::ControlFlow::Wait);}
                }
            }
            _=>()
        }
    }
    fn new_events(&mut self,events:&ActiveEventLoop,cause:winit::event::StartCause){
        if matches!(cause,winit::event::StartCause::ResumeTimeReached{..}){
            events.set_control_flow(winit::event_loop::ControlFlow::Wait);
            if let Some(w)=&self.window{w.request_redraw();}
        }
    }
}

fn main(){
    let mut desktop=Desktop{graphics:None,input:None,window:None,gui:Default::default(),editor:EditorApp::new(),first:true};
    EventLoop::new().unwrap().run_app(&mut desktop).unwrap();
}