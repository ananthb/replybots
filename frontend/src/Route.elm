module Route exposing (Route(..), fromUrl, href, toPath)

{-| URL parsing. The list here must stay in step with `is_app_route` in
`src/lib.rs`: the worker only serves the SPA shell for paths it recognises,
so a route added here without a matching arm there 404s on a hard refresh
(it would still work when reached by in-app navigation, which is the
confusing part).
-}

import Html
import Html.Attributes
import Url exposing (Url)
import Url.Parser as Parser exposing ((</>), Parser, oneOf, s, string, top)


type Route
    = Landing
    | Demo
    | Terms
    | Privacy
    | DataDeletion
    | Login
    | Wizard
    | Dashboard
      -- Sub-pages of the signed-in app. Kept as distinct routes rather than
      -- tab state so they're linkable and the back button works.
    | DashboardBots
    | DashboardBotEdit String
    | DashboardConversations
    | DashboardBilling
    | DashboardSettings
    | NotFound


parser : Parser (Route -> a) a
parser =
    oneOf
        [ Parser.map Landing top
        , Parser.map Demo (s "demo")
        , Parser.map Terms (s "terms")
        , Parser.map Privacy (s "privacy")
        , Parser.map DataDeletion (s "data-deletion")
        , Parser.map Login (s "login")
        , Parser.map Wizard (s "wizard")
        , Parser.map DashboardBotEdit (s "dashboard" </> s "bots" </> string </> s "edit")
        , Parser.map DashboardBots (s "dashboard" </> s "bots")
        , Parser.map DashboardBots (s "dashboard" </> s "channels")
        , Parser.map DashboardConversations (s "dashboard" </> s "conversations")
        , Parser.map DashboardConversations (s "dashboard" </> s "handovers")
        , Parser.map DashboardBilling (s "dashboard" </> s "credits")
        , Parser.map DashboardBilling (s "dashboard" </> s "billing")
        , Parser.map DashboardSettings (s "dashboard" </> s "settings")
        , Parser.map Dashboard (s "dashboard")
        ]


fromUrl : Url -> Route
fromUrl url =
    Parser.parse parser url |> Maybe.withDefault NotFound


toPath : Route -> String
toPath route =
    case route of
        Landing ->
            "/"

        Demo ->
            "/demo"

        Terms ->
            "/terms"

        Privacy ->
            "/privacy"

        DataDeletion ->
            "/data-deletion"

        Login ->
            "/login"

        Wizard ->
            "/wizard"

        Dashboard ->
            "/dashboard"

        DashboardBots ->
            "/dashboard/bots"

        DashboardBotEdit id ->
            "/dashboard/bots/" ++ id ++ "/edit"

        DashboardConversations ->
            "/dashboard/conversations"

        DashboardBilling ->
            "/dashboard/billing"

        DashboardSettings ->
            "/dashboard/settings"

        NotFound ->
            "/"


href : Route -> Html.Attribute msg
href route =
    Html.Attributes.href (toPath route)
