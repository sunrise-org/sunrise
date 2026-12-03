use super::Dim;

impl crate::game::ServerGame<'_> {
    pub(in crate::game) fn tick_level_weather(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) {
        let _rng = crate::rng_count::guard_consumer(crate::rng_count::Consumer::WeatherCycle);
        let parameters = lp.common.lv.world.weather;
        let here = lp.common.lv.dim();
        let advance = self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::ADVANCE_WEATHER);
        let world = if dim == here {
            &mut lp.common.lv.world
        } else if let Some(parked) = self.server.levels.0.parked_mut(dim) {
            &mut parked.lv.world
        } else {
            return;
        };
        if !world.shape.can_have_weather(dim == Dim::End) {
            return;
        }
        if dim != here {
            world.weather.copy_parameters_from(parameters);
        }
        if advance {
            world.weather.tick_timers(&mut world.random);
        }
        world.weather.tick_levels();
        if dim != here {
            let parameters = world.weather;
            lp.common.lv.world.weather.copy_parameters_from(parameters);
        }
    }

    pub(in crate::game) fn set_weather_parameters(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        origin_dimension: &str,
        clear_ticks: i32,
        weather_ticks: i32,
        raining: bool,
        thundering: bool,
    ) -> bool {
        let mut cancel = false;
        self.native_weather_change(
            lp,
            origin_dimension,
            clear_ticks,
            weather_ticks,
            raining,
            thundering,
            &mut cancel,
        );
        if cancel {
            return false;
        }

        let weather = &mut lp.common.lv.world.weather;
        weather.clear_time = clear_ticks;
        weather.rain_time = weather_ticks;
        weather.thunder_time = weather_ticks;
        weather.raining = raining;
        weather.thundering = thundering;
        true
    }

    pub(in crate::game) fn tick_weather_effects(&mut self) {
        if self.common.flash > 0 {
            self.common.flash -= 1;
        }
        // The rain sounds come with the rain splashes (`tick_particles`).
    }
}
