-- The compositor of the login screen: Hyprland --config /usr/share/greetlock/greeter/hyprland.lua
-- No key bindings: whoever is in front of the machine could use them
hl.config({
    misc = {
        disable_hyprland_logo = true,
        disable_splash_rendering = true,
        -- It would be over the login screen. greetd starts this one again if it crashes, as start-hyprland would
        disable_watchdog_warning = true,
    },
    ecosystem = { no_update_news = true, no_donation_nag = true },
    xwayland = { enabled = false },
})
hl.on("hyprland.start", function() hl.exec_cmd("greetlock greeter") end)
