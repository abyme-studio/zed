//! What a move of the focus and a press draw again, where a window redraws views alone
//! ([`Window::set_redraws_views_alone`]) and where it does not.

use crate::{
    self as gpui, AnyWindowHandle, AppContext as _, Bounds, Context, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, InteractiveElement as _, IntoElement, KeyBinding,
    ListAlignment, ListState, Modifiers, MouseButton, ParentElement as _, Pixels, Render,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, TestAppContext,
    UTF16Selection, VisualTestContext, Window, canvas, div, list, point, px,
};
use std::ops::Range;

actions!(redraw_test, [Named]);

/// A focusable text field in a cached view of its own.
struct Field {
    focus: FocusHandle,
    text: String,
    marked: Option<String>,
    renders: usize,
    acted: usize,
    presses_shown: bool,
    clicks: usize,
    labelled: bool,
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let view = cx.entity();
        let focus = self.focus.clone();
        let field = div()
            .id("field")
            .size_full()
            .key_context("Field")
            .track_focus(&self.focus)
            .focus(|style| style.bg(gpui::red()))
            .on_action(cx.listener(|this, _: &Named, _, _| this.acted += 1))
            .on_click(cx.listener(|this, _, _, _| this.clicks += 1))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                    },
                )
                .size_full(),
            );
        let field = if self.labelled {
            field.role(gpui::Role::TextInput)
        } else {
            field
        };
        if self.presses_shown {
            field.active(|style| style.bg(gpui::blue()))
        } else {
            field
        }
    }
}

impl EntityInputHandler for Field {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|marked| 0..marked.len())
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.marked = None;
        self.text.push_str(text);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.marked = Some(text.to_string());
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Two groups of two fields, each group a cached view with a focus of its own that says whether it
/// holds the window's.
struct Group {
    focus: FocusHandle,
    fields: Vec<Entity<Field>>,
    holds: bool,
}

impl Render for Group {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.holds = self
            .fields
            .iter()
            .any(|field| field.read(cx).focus.is_focused(window));
        div()
            .size_full()
            .track_focus(&self.focus)
            .children(self.fields.iter().map(|field| {
                field
                    .clone()
                    .cached(StyleRefinement::default().w(px(100.)).h(px(20.)))
            }))
    }
}

struct Root {
    groups: Vec<Entity<Group>>,
    /// Boxes drawn before the groups and beside them, so what the groups record stands further on.
    lines: usize,
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let lines = (0..self.lines).map(|line| {
            div()
                .id(line)
                .absolute()
                .left(px(200.))
                .top(px(20. * line as f32))
                .size(px(20.))
                .bg(gpui::green())
                .hover(|style| style.bg(gpui::blue()))
                .child("line")
        });
        let groups = self.groups.iter().map(|group| {
            group
                .clone()
                .cached(StyleRefinement::default().w(px(100.)).h(px(40.)))
        });
        div().size_full().children(lines).children(groups)
    }
}

struct Page {
    window: AnyWindowHandle,
    root: Entity<Root>,
    groups: Vec<Entity<Group>>,
    fields: Vec<Entity<Field>>,
}

fn field(cx: &mut gpui::App, index: isize) -> Entity<Field> {
    cx.new(|cx| Field {
        focus: cx.focus_handle().tab_index(index).tab_stop(true),
        text: String::new(),
        marked: None,
        renders: 0,
        acted: 0,
        presses_shown: false,
        clicks: 0,
        labelled: false,
    })
}

fn page(cx: &mut TestAppContext, alone: bool) -> Page {
    cx.update(|cx| cx.bind_keys([KeyBinding::new("ctrl-a", Named, Some("Field"))]));
    let fields: Vec<_> = (0..4).map(|i| cx.update(|cx| field(cx, i))).collect();
    let groups: Vec<_> = fields
        .chunks(2)
        .map(|fields| {
            cx.new(|cx| Group {
                focus: cx.focus_handle(),
                fields: fields.to_vec(),
                holds: false,
            })
        })
        .collect();
    let window = cx.add_window({
        let groups = groups.clone();
        move |window, _| {
            window.set_redraws_views_alone(alone);
            // The first key after a press draws the whole window otherwise, whatever it changed.
            window.set_keyboard_hides_hover(false);
            Root { groups, lines: 2 }
        }
    });
    let page = Page {
        window: window.into(),
        root: window.root(cx).expect("the root"),
        groups,
        fields,
    };
    cx.update_window(page.window, |_, window, _| window.activate_window())
        .expect("window exists");
    cx.run_until_parked();
    page
}

impl Page {
    fn focus(&self, cx: &mut TestAppContext, index: usize) {
        let focus = self.fields[index].read_with(cx, |field, _| field.focus.clone());
        cx.update_window(self.window, |_, window, cx| window.focus(&focus, cx))
            .expect("window exists");
        cx.run_until_parked();
    }

    fn renders(&self, cx: &TestAppContext) -> Vec<usize> {
        self.each(cx, |field| field.renders)
    }

    fn each<R>(&self, cx: &TestAppContext, what: impl Fn(&Field) -> R) -> Vec<R> {
        self.fields
            .iter()
            .map(|field| field.read_with(cx, |field, _| what(field)))
            .collect()
    }

    /// How often each field was drawn while `run` ran.
    fn drawn(&self, cx: &mut TestAppContext, run: impl FnOnce(&mut TestAppContext)) -> Vec<usize> {
        let before = self.renders(cx);
        run(cx);
        let after = self.renders(cx);
        after.iter().zip(before).map(|(a, b)| a - b).collect()
    }

    fn press(&self, cx: &mut TestAppContext, index: usize) {
        let at = point(px(10.), px(10. + 20. * index as f32));
        let mut cx = VisualTestContext::from_window(self.window, cx);
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    }

    fn release(&self, cx: &mut TestAppContext, index: usize) {
        let at = point(px(10.), px(10. + 20. * index as f32));
        let mut cx = VisualTestContext::from_window(self.window, cx);
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }

    /// The tops of the red boxes drawn: the fields that show the focus.
    fn red(&self, cx: &mut TestAppContext) -> Vec<f32> {
        cx.update_window(self.window, |_, window, _| {
            let scale = window.scale_factor();
            let quads = &window.rendered_frame.scene.quads;
            quads
                .iter()
                .filter(|quad| quad.background.solid == gpui::red())
                .map(|quad| quad.bounds.origin.y.0 / scale)
                .collect()
        })
        .expect("window exists")
    }
}

#[gpui::test]
fn a_move_of_the_focus_draws_every_view_by_default(cx: &mut TestAppContext) {
    let page = page(cx, false);
    page.focus(cx, 0);
    assert_eq!(page.drawn(cx, |cx| page.focus(cx, 1)), [1, 1, 1, 1]);
}

#[gpui::test]
fn a_move_of_the_focus_draws_the_views_it_changes_alone(cx: &mut TestAppContext) {
    let page = page(cx, true);
    page.focus(cx, 0);
    assert_eq!(page.red(cx), [0.]);

    assert_eq!(page.drawn(cx, |cx| page.focus(cx, 1)), [1, 1, 0, 0]);
    assert_eq!(page.red(cx), [20.]);
    let holds = |cx: &TestAppContext| {
        let holds = |group: &Entity<Group>| group.read_with(cx, |group, _| group.holds);
        page.groups.iter().map(holds).collect::<Vec<_>>()
    };
    assert_eq!(holds(cx), [true, false]);

    // Into the other group: the views around both follow it.
    assert_eq!(page.drawn(cx, |cx| page.focus(cx, 2)), [0, 1, 1, 0]);
    assert_eq!(page.red(cx), [40.]);
    assert_eq!(holds(cx), [false, true]);

    let blurred = page.drawn(cx, |cx| {
        cx.update_window(page.window, |_, window, cx| window.blur(cx))
            .expect("window exists");
        cx.run_until_parked();
    });
    assert_eq!(blurred, [0, 0, 1, 0]);
    assert!(page.red(cx).is_empty());
    assert_eq!(holds(cx), [false, false]);
}

#[gpui::test]
fn several_moves_before_a_frame_draw_the_first_and_the_last_place(cx: &mut TestAppContext) {
    let page = page(cx, true);
    page.focus(cx, 0);
    let focuses = page.each(cx, |field| field.focus.clone());
    cx.update_window(page.window, |_, window, cx| {
        for focus in &focuses[1..] {
            window.focus(focus, cx);
        }
        window.draw(cx).clear(cx);
        let quads = &window.rendered_frame.scene.quads;
        let red = quads.iter().filter(|q| q.background.solid == gpui::red());
        assert_eq!(red.count(), 1);
    })
    .expect("window exists");
    assert_eq!(page.red(cx), [60.]);
}

#[gpui::test]
fn keys_go_to_the_new_place_at_once_and_no_longer_to_the_old(cx: &mut TestAppContext) {
    let page = page(cx, true);
    page.focus(cx, 0);
    cx.simulate_keystrokes(page.window, "ctrl-a");
    cx.simulate_input(page.window, "a");
    assert_eq!(page.each(cx, |field| field.acted), [1, 0, 0, 0]);

    // The key comes before any frame has drawn the move.
    let third = page.fields[3].read_with(cx, |field, _| field.focus.clone());
    cx.update_window(page.window, |_, window, cx| {
        window.focus(&third, cx);
        window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-a").expect("a key"), cx);
        window.dispatch_keystroke(gpui::Keystroke::parse("b").expect("a key"), cx);
    })
    .expect("window exists");
    assert_eq!(page.each(cx, |field| field.acted), [1, 0, 0, 1]);
    assert_eq!(
        page.each(cx, |field| field.text.clone()),
        ["a", "", "", "b"]
    );

    // And back to a view kept as it was meanwhile.
    page.focus(cx, 1);
    page.focus(cx, 0);
    cx.simulate_keystrokes(page.window, "ctrl-a");
    cx.simulate_input(page.window, "c");
    assert_eq!(page.each(cx, |field| field.acted), [2, 0, 0, 1]);
    assert_eq!(
        page.each(cx, |field| field.text.clone()),
        ["ac", "", "", "b"]
    );

    cx.update_window(page.window, |_, window, cx| window.blur(cx))
        .expect("window exists");
    cx.simulate_keystrokes(page.window, "ctrl-a");
    cx.simulate_input(page.window, "d");
    assert_eq!(page.each(cx, |field| field.acted), [2, 0, 0, 1]);
    assert_eq!(
        page.each(cx, |field| field.text.clone()),
        ["ac", "", "", "b"]
    );
}

#[gpui::test]
fn a_composed_word_goes_to_the_field_that_has_the_focus(cx: &mut TestAppContext) {
    let page = page(cx, true);
    let compose = |cx: &mut TestAppContext, text: &str, done: bool| {
        cx.update_window(page.window, |_, window, cx| {
            let mut handler = window
                .platform_window
                .take_input_handler()
                .expect("a field takes text");
            if done {
                handler.dispatch_input(text, window, cx);
            }
            window.platform_window.set_input_handler(handler);
        })
        .expect("window exists");
        if !done {
            use crate::PlatformWindow as _;
            let mut window = cx.test_window(page.window);
            let mut handler = window.take_input_handler().expect("a field takes text");
            handler.replace_and_mark_text_in_range(None, text, None);
            window.set_input_handler(handler);
        }
        cx.run_until_parked();
    };
    page.focus(cx, 0);
    page.focus(cx, 2);
    compose(cx, "ni", false);
    let marked = |cx: &TestAppContext| page.each(cx, |field| field.marked.clone());
    assert_eq!(marked(cx), [None, None, Some("ni".into()), None]);
    compose(cx, "你", true);
    assert_eq!(marked(cx), [None, None, None, None]);
    assert_eq!(
        page.each(cx, |field| field.text.clone()),
        ["", "", "你", ""]
    );
}

#[gpui::test]
fn focus_listeners_and_tab_stops_follow_a_move_that_keeps_views(cx: &mut TestAppContext) {
    let page = page(cx, true);
    let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let _listeners: Vec<Subscription> = cx
        .update_window(page.window, |_, window, cx| {
            let handles = |name: &'static str,
                           focus: FocusHandle,
                           window: &mut Window,
                           cx: &mut gpui::App| {
                let (to_in, to_out) = (heard.clone(), heard.clone());
                [
                    window.on_focus_in(&focus, cx, move |_, _| {
                        to_in.borrow_mut().push(format!("in {name}"))
                    }),
                    window.on_focus_out(&focus, cx, move |_, _, _| {
                        to_out.borrow_mut().push(format!("out {name}"))
                    }),
                ]
            };
            let mut all = Vec::new();
            for (name, group) in ["left", "right"].into_iter().zip(&page.groups) {
                let focus = group.read(cx).focus.clone();
                all.extend(handles(name, focus, window, cx));
            }
            for (name, field) in ["0", "1", "2", "3"].into_iter().zip(&page.fields) {
                let focus = field.read(cx).focus.clone();
                all.extend(handles(name, focus, window, cx));
            }
            all
        })
        .expect("window exists");
    let said = |run: &mut dyn FnMut(&mut TestAppContext), cx: &mut TestAppContext| {
        heard.borrow_mut().clear();
        run(cx);
        cx.run_until_parked();
        let mut said = heard.borrow().clone();
        said.sort();
        said
    };
    assert_eq!(said(&mut |cx| page.focus(cx, 0), cx), ["in 0", "in left"]);
    let tab = &mut |cx: &mut TestAppContext| {
        cx.update_window(page.window, |_, window, cx| window.focus_next(cx))
            .expect("window exists")
    };
    assert_eq!(said(tab, cx), ["in 1", "out 0"]);
    assert_eq!(said(tab, cx), ["in 2", "in right", "out 1", "out left"]);

    // Three at once, with no frame between them, go round from the third to the second.
    let three = &mut |cx: &mut TestAppContext| {
        cx.update_window(page.window, |_, window, cx| {
            for _ in 0..3 {
                window.focus_next(cx);
            }
        })
        .expect("window exists")
    };
    assert_eq!(said(three, cx), ["in 1", "in left", "out 2", "out right"]);
    assert_eq!(page.red(cx), [20.]);
}

#[gpui::test]
fn an_element_no_frame_has_drawn_takes_the_focus(cx: &mut TestAppContext) {
    let page = page(cx, true);
    page.focus(cx, 0);
    let new = cx.update(|cx| field(cx, 9));
    cx.update_window(page.window, |_, window, cx| {
        page.groups[1].update(cx, |group, cx| {
            group.fields[1] = new.clone();
            cx.notify();
        });
        let focus = new.read(cx).focus.clone();
        window.focus(&focus, cx);
    })
    .expect("window exists");
    cx.simulate_keystrokes(page.window, "ctrl-a");
    assert_eq!(new.read_with(cx, |field, _| field.acted), 1);
    assert_eq!(page.red(cx), [60.]);

    // It goes, and the focus is given back to the field that had it.
    cx.update_window(page.window, |_, window, cx| {
        page.groups[1].update(cx, |group, cx| {
            group.fields[1] = page.fields[3].clone();
            cx.notify();
        });
        let focus = page.fields[0].read(cx).focus.clone();
        window.focus(&focus, cx);
    })
    .expect("window exists");
    cx.simulate_keystrokes(page.window, "ctrl-a");
    assert_eq!(new.read_with(cx, |field, _| field.acted), 1);
    assert_eq!(page.each(cx, |field| field.acted), [1, 0, 0, 0]);
    assert_eq!(page.red(cx), [0.]);
}

/// A list draws the row with the focus though it is out of view, which it learns only as it is
/// drawn itself.
#[gpui::test]
fn a_row_a_list_holds_out_of_view_takes_the_focus(cx: &mut TestAppContext) {
    struct Rows {
        state: ListState,
        fields: Vec<Entity<Field>>,
    }
    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let fields = self.fields.clone();
            list(self.state.clone(), move |index, _, _| {
                let style = StyleRefinement::default().w(px(100.)).h(px(20.));
                fields[index].clone().cached(style).into_any_element()
            })
            .size_full()
        }
    }
    struct Around(Entity<Rows>);
    impl Render for Around {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let style = StyleRefinement::default().w(px(100.)).h(px(60.));
            self.0.clone().cached(style)
        }
    }

    cx.update(|cx| cx.bind_keys([KeyBinding::new("ctrl-a", Named, Some("Field"))]));
    let fields: Vec<_> = (0..50).map(|i| cx.update(|cx| field(cx, i))).collect();
    let state = ListState::new(0, ListAlignment::Top, px(0.));
    let focuses: Vec<_> = cx.read(|cx| {
        let focus = |field: &Entity<Field>| Some(field.read(cx).focus.clone());
        fields.iter().map(focus).collect()
    });
    state.splice_focusable(0..0, focuses.clone());
    let rows = cx.new(|_| Rows {
        state,
        fields: fields.clone(),
    });
    let window = cx.add_window(|window, _| {
        window.set_redraws_views_alone(true);
        window.set_keyboard_hides_hover(false);
        Around(rows)
    });
    cx.run_until_parked();
    let far = focuses[40].clone().expect("a focus");
    cx.update_window(window.into(), |_, window, cx| window.focus(&far, cx))
        .expect("window exists");
    cx.simulate_keystrokes(window.into(), "ctrl-a");
    assert_eq!(fields[40].read_with(cx, |field, _| field.acted), 1);
}

#[gpui::test]
fn a_press_draws_the_view_that_shows_it_or_none(cx: &mut TestAppContext) {
    let page = page(cx, true);
    page.focus(cx, 2);

    // Nothing of it is drawn otherwise while it is pressed.
    assert_eq!(page.drawn(cx, |cx| page.press(cx, 2)), [0, 0, 0, 0]);
    assert_eq!(page.drawn(cx, |cx| page.release(cx, 2)), [0, 0, 0, 0]);
    assert_eq!(page.each(cx, |field| field.clicks), [0, 0, 1, 0]);

    page.fields[2].update(cx, |field, cx| {
        field.presses_shown = true;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(page.drawn(cx, |cx| page.press(cx, 2)), [0, 0, 1, 0]);
    assert_eq!(page.drawn(cx, |cx| page.release(cx, 2)), [0, 0, 1, 0]);
    assert_eq!(page.each(cx, |field| field.clicks), [0, 0, 2, 0]);

    // One that moves the focus draws the two views it moves between.
    assert_eq!(page.drawn(cx, |cx| page.press(cx, 1)), [0, 1, 1, 0]);
    assert_eq!(page.red(cx), [20.]);
}

#[gpui::test]
fn a_press_moves_the_focus_unless_the_app_says_not(cx: &mut TestAppContext) {
    for moves in [true, false] {
        let page = page(cx, false);
        cx.update_window(page.window, |_, window, _| {
            window.set_press_moves_focus(moves)
        })
        .expect("window exists");
        page.focus(cx, 0);
        page.press(cx, 2);
        page.release(cx, 2);
        assert_eq!(page.red(cx), [if moves { 40. } else { 0. }]);
        assert_eq!(page.each(cx, |field| field.clicks), [0, 0, 1, 0]);
    }
}

#[gpui::test]
fn a_press_draws_every_view_by_default(cx: &mut TestAppContext) {
    let page = page(cx, false);
    assert_eq!(page.drawn(cx, |cx| page.press(cx, 2)), [1, 1, 1, 1]);
    assert_eq!(page.drawn(cx, |cx| page.release(cx, 2)), [1, 1, 1, 1]);
}

/// Views reused inside a view reused whole keep their place: once the view around them is drawn
/// again they are still reused.
#[gpui::test]
fn views_inside_a_view_reused_whole_are_reused_after_it(cx: &mut TestAppContext) {
    let page = page(cx, true);
    let notify = |cx: &mut TestAppContext, index: usize| {
        page.fields[index].update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    };
    for _ in 0..3 {
        // The right group is reused whole, and then one of the two inside it changes.
        assert_eq!(page.drawn(cx, |cx| notify(cx, 0)), [1, 0, 0, 0]);
        assert_eq!(page.drawn(cx, |cx| notify(cx, 1)), [0, 1, 0, 0]);
        assert_eq!(page.drawn(cx, |cx| notify(cx, 2)), [0, 0, 1, 0]);
    }
}

/// A window that draws views alone shows and hears what one that draws them all does, whatever
/// comes in whatever order.
#[gpui::test]
fn a_window_that_redraws_views_alone_is_as_one_that_draws_them_all(cx: &mut TestAppContext) {
    let pages = [page(cx, true), page(cx, false)];
    for page in &pages {
        for (index, field) in page.fields.iter().enumerate() {
            field.update(cx, |field, cx| {
                field.presses_shown = index % 2 == 0;
                cx.notify();
            });
        }
        cx.run_until_parked();
    }
    let mut seed = 1u64;
    let mut any = |of: u64| {
        seed = seed * 48271 % 2147483647;
        (seed / 7 % of) as usize
    };
    for step in 0..400 {
        let (what, index) = (any(10), any(4));
        for page in &pages {
            match what {
                0 | 1 => page.focus(cx, index),
                2 => page.press(cx, index),
                3 => page.release(cx, index),
                4 => {
                    page.fields[index].update(cx, |_, cx| cx.notify());
                    cx.run_until_parked();
                }
                5 => {
                    cx.update_window(page.window, |_, window, cx| match index {
                        0 => window.blur(cx),
                        1 => window.focus_prev(cx),
                        _ => window.focus_next(cx),
                    })
                    .expect("window exists");
                    cx.run_until_parked();
                }
                6 => cx.simulate_keystrokes(page.window, "ctrl-a"),
                7 => cx.simulate_input(page.window, "x"),
                8 => {
                    page.root.update(cx, |root, cx| {
                        root.lines = index;
                        cx.notify();
                    });
                    cx.run_until_parked();
                }
                _ => {
                    page.groups[index % 2].update(cx, |group, cx| {
                        group.fields.reverse();
                        cx.notify();
                    });
                    cx.run_until_parked();
                }
            }
        }
        let is = |page: &Page, cx: &mut TestAppContext| {
            let said = page.each(cx, |field| (field.text.clone(), field.acted, field.clicks));
            let holds = |group: &Entity<Group>| group.read_with(cx, |group, _| group.holds);
            let holds: Vec<_> = page.groups.iter().map(holds).collect();
            let focus = page.each(cx, |field| field.focus.clone());
            let drawn = cx
                .update_window(page.window, |_, window, _| {
                    let frame = &window.rendered_frame;
                    let quads: Vec<_> = frame
                        .scene
                        .quads
                        .iter()
                        .map(|quad| (quad.order, quad.bounds, quad.background.solid))
                        .collect();
                    let hitboxes: Vec<_> =
                        frame.hitboxes.iter().map(|hitbox| hitbox.bounds).collect();
                    let focused = focus.iter().position(|focus| focus.is_focused(window));
                    let path = frame.focus_path().len();
                    let stops = frame.tab_stops.tab_stop_count();
                    (format!("{quads:?}"), hitboxes, focused, path, stops)
                })
                .expect("window exists");
            (said, holds, drawn)
        };
        assert_eq!(
            is(&pages[0], cx),
            is(&pages[1], cx),
            "step {step}, {what} at {index}"
        );
    }
}

#[gpui::test]
fn the_accessibility_tree_follows_the_focus(cx: &mut TestAppContext) {
    let page = page(cx, true);
    for field in &page.fields {
        field.update(cx, |field, cx| {
            field.labelled = true;
            cx.notify();
        });
    }
    cx.update_window(page.window, |_, window, _| {
        window.simulate_accessibility_activation()
    })
    .expect("window exists");
    page.focus(cx, 0);
    let focused = |cx: &mut TestAppContext| {
        cx.update_window(page.window, |_, window, _| {
            let (nodes, focus) = window.accessibility_nodes();
            let focus = focus.expect("a focused node");
            let bounds = nodes
                .iter()
                .find(|(id, _)| *id == focus)
                .and_then(|(_, node)| node.bounds());
            (
                nodes.len(),
                bounds.expect("the focused node's box").y0 / window.scale_factor() as f64,
            )
        })
        .expect("window exists")
    };
    let nodes = focused(cx).0;
    for index in [1, 3, 2, 0, 0, 3] {
        page.focus(cx, index);
        assert_eq!(focused(cx), (nodes, 20. * index as f64));
    }
}
