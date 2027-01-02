use super::*;

const NONE: Modifiers = Modifiers {
    shift: false,
    ctrl: false,
    alt: false,
    logo: false,
};
const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };

fn motion(x: f64) -> Input {
    Input::Motion {
        x,
        y: 1.0,
        modifiers: NONE,
    }
}

fn button(pressed: bool) -> Input {
    Input::Button {
        button: 0x110,
        pressed,
        modifiers: NONE,
    }
}

fn wheel(y: f64, unit: Unit, ended: bool, modifiers: Modifiers) -> Input {
    Input::Wheel {
        x: 0.5,
        y,
        unit,
        ended,
        modifiers,
    }
}

fn queued(inputs: impl IntoIterator<Item = Input>) -> Vec<Input> {
    let mut queue = Queue::default();
    for input in inputs {
        queue.push(input);
    }
    std::iter::from_fn(|| queue.pop()).collect()
}

#[test]
fn only_the_latest_position_waits_and_clicks_keep_theirs() {
    let inputs = [
        motion(1.0),
        motion(2.0),
        button(true),
        motion(3.0),
        motion(4.0),
        button(false),
        Input::Leave,
        Input::Leave,
        motion(5.0),
    ];
    assert_eq!(
        queued(inputs),
        [
            motion(2.0),
            button(true),
            motion(4.0),
            button(false),
            Input::Leave,
            motion(5.0),
        ]
    );
}

#[test]
fn a_wheel_adds_up_as_long_as_it_means_the_same() {
    let inputs = [
        wheel(1.0, Unit::Lines, false, NONE),
        wheel(2.0, Unit::Lines, false, NONE),
        wheel(1.0, Unit::Lines, false, CTRL),
        wheel(7.0, Unit::Pixels, false, CTRL),
        wheel(1.0, Unit::Pixels, true, CTRL),
        wheel(4.0, Unit::Pixels, false, CTRL),
    ];
    let sum = |y, unit, ended, modifiers| Input::Wheel {
        x: 1.0,
        y,
        unit,
        ended,
        modifiers,
    };
    assert_eq!(
        queued(inputs),
        [
            sum(3.0, Unit::Lines, false, NONE),
            wheel(1.0, Unit::Lines, false, CTRL),
            sum(8.0, Unit::Pixels, true, CTRL),
            wheel(4.0, Unit::Pixels, false, CTRL),
        ]
    );
}

#[test]
fn an_app_that_is_stuck_loses_the_pointer() {
    let clicks = (0..LONGEST_QUEUE).map(|count| button(count % 2 == 0));
    assert_eq!(
        queued(clicks.chain([button(true)])),
        [Input::Leave, button(true)]
    );
}
