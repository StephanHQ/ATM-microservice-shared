// shared/trading_specs/src/macros.rs

#[macro_export]
macro_rules! params {
    ($(#[$about:meta])* pub struct $Name:ident { $($body:tt)* }) => {
        $(#[$about])*
        #[derive(Clone, Debug, ::serde::Serialize, ::serde::Deserialize, ::schemars::JsonSchema)]
        pub struct $Name { $($body)* }
    };
}

#[macro_export]
macro_rules! strategy {
    (
        $(#[$about:meta])*
        name = $id:literal,
        display = $display:literal,
        struct $Ty:ident,
        output $Out:ty,
        params $Params:ident { $($params:tt)* },
        init(|$p:ident $(, $setup:ident)?| $init_body:expr),
        $(warmup(|$s:ident| $warmup_body:expr),)?
        
        update(|$state:ident, $candle:ident, $ctx:ident, $trace:ident| $update_body:expr)

        $(, update_trade(|$t_state:ident, $t_trade:ident, $t_ctx:ident, $t_trace:ident| $trade_body:expr))?
        
        $(, role = $role:literal)?
        $(, pane = $pane:literal)?
        $(,)?
    ) => {
        $crate::params! {
            $(#[$about])*
            pub struct $Params { $($params)* }
        }

        impl $crate::StrategySpec for $Ty {
            type Params = $Params;
            type Output = $Out;
            const ID: &'static str = $id;
        }

        impl crate::StrategySpec for $Ty {
            type Params = $Params;
            type Output = $Out;
            type Input  = indicators_core::prelude::CandleView;
            const ID: &'static str = $id;

            fn init($p: &Self::Params, _setup: &mut crate::runtime::Setup) -> Self {
                $(let $setup = _setup;)? 
                $init_body
            }

            fn warmup_bars(&self) -> usize {
                let _ = self;
                $crate::strategy!(@warmup self, $($s, $warmup_body)?)
            }

            fn update(
                &mut self, 
                _c: &Self::Input, 
                _cx: &crate::context::Context,
                _tr: &mut crate::types::TraceLog
            ) -> Option<Self::Output> {
                let $state = self;
                let $candle = _c;
                let $ctx = _cx;
                let $trace = _tr;
                $update_body
            }

            fn update_trade(
                &mut self,
                _t: &indicators_core::prelude::TradeView,
                _cx: &crate::context::Context,
                _tr: &mut crate::types::TraceLog
            ) -> Option<Self::Output> {
                $(
                    let $t_state = self;
                    let $t_trade = _t;
                    let $t_ctx = _cx;
                    let $t_trace = _tr;
                    return $trade_body;
                )?
                #[allow(unreachable_code)]
                None
            }
        }

        impl $crate::StrategyUi for $Ty {
            fn display_name() -> &'static str { $display }
            fn output_descriptor() -> $crate::OutputDescriptor {
                $crate::OutputDescriptor {
                    kind: "strategy",
                    series_role: $crate::strategy!(@role $($role)?),
                    preferred_pane: $crate::strategy!(@pane $($pane)?),
                    domain_min: None,
                    domain_max: None,
                    fields: &[],
                    is_computational: true,
                    lines: &[],
                    preserve_on_wipe: false,
                    level_render: None,
                }
            }
        }

        inventory::submit! {
            $crate::StrategyRegistry(|| $crate::make_strategy_descriptor::<$Ty>())
        }
        
        crate::register_strategy_factory!($id, $Ty, $Params);
    };

    (@warmup $self:ident, $s:ident, $body:expr) => {{
        let $s = $self;
        $body
    }};
    (@warmup $self:ident,) => { 0 };
    (@role $v:literal) => { $v };
    (@role) => { "strategy" };
    (@pane $v:literal) => { $v };
    (@pane) => { "overlay" };
}

#[macro_export]
macro_rules! series_indicator {
    (
        $(#[$about:meta])*
        name = $id:literal,
        display = $display:literal,
        struct $Ty:ident,
        params $Params:ident { $($params:tt)* },
        $(warmup = $warmup:expr,)?
        $(role = $role:literal,)?
        $(pane = $pane:literal,)?
        $(domain = [$min:expr, $max:expr],)?
        $(is_computational = $comp:expr,)?
        $(preserve_on_wipe = $preserve:expr,)?
        $(plot = { $($plot:tt)* })?
        $(,)?
    ) => {
        $crate::params! {
            $(#[$about])*
            pub struct $Params { $($params)* }
        }

        impl $crate::IndicatorSpec for $Ty {
            type Params = $Params;
            type Output = $crate::SeriesPoint;
            const ID: &'static str = $id;
        }

        impl $crate::IndicatorUi for $Ty {
            fn display_name() -> &'static str { $display }
            fn output_descriptor() -> $crate::OutputDescriptor {
                const LINE_DESC: $crate::LineDescriptor = 
                    $crate::series_indicator!(@const_line_desc $id, $($($plot)*)?);
                
                $crate::OutputDescriptor {
                    kind: "series",
                    series_role: $crate::series_indicator!(@role $($role)?),
                    preferred_pane: $crate::series_indicator!(@pane $($pane)?),
                    domain_min: $crate::series_indicator!(@optmin $($min)?),
                    domain_max: $crate::series_indicator!(@optmax $($max)?),
                    fields: &[
                        $crate::OutputField { name: "value", typ: "f64" }
                    ],
                    is_computational: $crate::series_indicator!(@comp $($comp)?),
                    lines: &[LINE_DESC],
                    preserve_on_wipe: $crate::series_indicator!(@preserve $($preserve)?),
                    level_render: None,
                }
            }
        }

        inventory::submit! {
            $crate::Registry(|| $crate::make_indicator_descriptor::<$Ty>())
        }
    };
    (@role $v:literal) => { $v };
    (@role) => { "ma" };
    (@pane $v:literal) => { $v };
    (@pane) => { "overlay" };
    (@optmin $x:expr) => { Some($x as f64) };
    (@optmin) => { None };
    (@optmax $x:expr) => { Some($x as f64) };
    (@optmax) => { None };
    (@comp $v:expr) => { $v };
    (@comp) => { true };
    (@preserve $v:expr) => { $v };
    (@preserve) => { false };
    (@const_line_desc $id:literal, ) => {
        $crate::LineDescriptor::default_series_line($id)
    };
    (@const_line_desc $id:literal, line_type: $lt:literal $(,)?) => {
        $crate::LineDescriptor {
            name: $id, line_type: $lt, line_style: Some("solid"), step_mode: None,
            line_width: Some(2.0), default_visible: true, color: None, pivot_kinds: None,
        }
    };
    (@const_line_desc $id:literal, line_type: $lt:literal, color: $c:literal $(,)?) => {
        $crate::LineDescriptor {
            name: $id, line_type: $lt, line_style: Some("solid"), step_mode: None,
            line_width: Some(2.0), default_visible: true, color: Some($c), pivot_kinds: None,
        }
    };
    (@const_line_desc $id:literal, line_width: $lw:expr $(,)?) => {
        $crate::LineDescriptor {
            name: $id, line_type: "line", line_style: Some("solid"), step_mode: None,
            line_width: Some($lw), default_visible: true, color: None, pivot_kinds: None,
        }
    };
    (@const_line_desc $id:literal, line_width: $lw:expr, color: $c:literal $(,)?) => {
        $crate::LineDescriptor {
            name: $id, line_type: "line", line_style: Some("solid"), step_mode: None,
            line_width: Some($lw), default_visible: true, color: Some($c), pivot_kinds: None,
        }
    };
    (@const_line_desc $id:literal, color: $c:literal $(,)?) => {
        $crate::LineDescriptor {
            name: $id, line_type: "line", line_style: Some("solid"), step_mode: None,
            line_width: Some(2.0), default_visible: true, color: Some($c), pivot_kinds: None,
        }
    };
}

#[macro_export]
macro_rules! events_indicator {
    (
        $(#[$about:meta])*
        name = $id:literal,
        display = $display:literal,
        struct $Ty:ident,
        output $Out:ty,
        params $Params:ident { $($params:tt)* },
        $(role = $role:literal,)?
        $(pane = $pane:literal,)?
        $(is_computational = $comp:expr,)?
        $(preserve_on_wipe = $preserve:expr,)?
        fields [ $( ($fname:literal, $ftype:literal) ),+ $(,)? ]
        $(, lines = [ $($line_def:tt)* ] )?
        // NEW: optional level_render specification
        $(, level_render = $lvl_render:expr )?
        $(,)?
    ) => {
        $crate::params! {
            $(#[$about])*
            pub struct $Params { $($params)* }
        }

        impl $crate::IndicatorSpec for $Ty {
            type Params = $Params;
            type Output = $Out;
            const ID: &'static str = $id;
        }

        impl $crate::IndicatorUi for $Ty {
            fn display_name() -> &'static str { $display }
            fn output_descriptor() -> $crate::OutputDescriptor {
                $crate::OutputDescriptor {
                    kind: "events",
                    series_role: $crate::events_indicator!(@role $($role)?),
                    preferred_pane: $crate::events_indicator!(@pane $($pane)?),
                    domain_min: None,
                    domain_max: None,
                    fields: &[
                        $( $crate::OutputField { name: $fname, typ: $ftype } ),+
                    ],
                    is_computational: $crate::events_indicator!(@comp $($comp)?),
                    lines: $crate::events_indicator!(@make_lines $($($line_def)*)?),
                    preserve_on_wipe: $crate::events_indicator!(@preserve $($preserve)?),
                    level_render: $crate::events_indicator!(@level_render $($lvl_render)?),
                }
            }
        }

        inventory::submit! {
            $crate::Registry(|| $crate::make_indicator_descriptor::<$Ty>())
        }
    };
    (@role $v:literal) => { $v };
    (@role) => { "events" };
    (@pane $v:literal) => { $v };
    (@pane) => { "overlay" };
    (@comp $v:expr) => { $v };
    (@comp) => { true };
    (@preserve $v:expr) => { $v };
    (@preserve) => { false };
    // level_render arms
    (@level_render $expr:expr) => { Some($expr) };
    (@level_render) => { None };
    (@make_lines) => { { const LINE: $crate::LineDescriptor = $crate::LineDescriptor::default_series_line("event"); &[LINE] } };
    (@make_lines $($line_def:tt)*) => { { const LINES: &[$crate::LineDescriptor] = &$crate::events_indicator!(@parse_lines_array $($line_def)*); LINES } };
    (@parse_lines_array $($line:tt),* $(,)?) => { [ $($crate::events_indicator!(@parse_line $line)),* ] };
    (@parse_line {
        name: $name:literal,
        line_type: $line_type:literal
        $(, line_style: $line_style:literal)?
        $(, step_mode: $step_mode:literal)?
        $(, line_width: $line_width:expr)?
        $(, default_visible: $default_visible:expr)?
        $(, color: $color:literal)?
        $(, pivot_kinds: [$($kind:literal),* $(,)?])?
        $(,)?
    }) => {
        $crate::LineDescriptor {
            name: $name, line_type: $line_type,
            line_style: $crate::events_indicator!(@opt_str $($line_style)?),
            step_mode: $crate::events_indicator!(@opt_str $($step_mode)?),
            line_width: $crate::events_indicator!(@opt_f64 $($line_width)?),
            default_visible: $crate::events_indicator!(@opt_bool $($default_visible)?),
            color: $crate::events_indicator!(@opt_str $($color)?),
            pivot_kinds: $crate::events_indicator!(@opt_kinds $($($kind),*)?),
        }
    };
    (@opt_str $v:literal) => { Some($v) };
    (@opt_str) => { None };
    (@opt_f64 $v:expr) => { Some($v) };
    (@opt_f64) => { None };
    (@opt_bool $v:expr) => { $v };
    (@opt_bool) => { true };
    (@opt_kinds $($kind:literal),+) => { Some(&[$($kind),+]) };
    (@opt_kinds) => { None };
}