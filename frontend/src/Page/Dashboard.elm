module Page.Dashboard exposing (Model, Msg, Tab(..), hasNotificationEmail, init, isValidEmail, subscriptions, switchTab, update, view)

{-| The signed-in app: WhatsApp bots, prepaid credits, settings.

Each tab owns one `RemoteData` field and fetches on first visit. Tabs are
real routes, so they're linkable and the back button works.

-}

import Api
import BotEditor
import Browser.Navigation as Nav
import Char
import Format
import Html exposing (Html, a, div, h1, h2, h3, input, label, li, p, section, span, text, ul)
import Html.Attributes exposing (checked, class, classList, type_)
import Html.Events exposing (onCheck, onClick)
import Json.Encode as E
import Ports
import RemoteData exposing (RemoteData(..))
import Route
import Ui


conversationsPageSize : Int
conversationsPageSize =
    20


type Tab
    = Bots
    | Conversations
    | Billing
    | Settings


type alias Model =
    { key : Nav.Key
    , tab : Tab
    , channels : Api.Data Api.WhatsAppView
    , conversations : Api.Data Api.ConversationsPage
    , conversationsPage : Int
    , includeExpired : Bool
    , pendingHandoversCount : Int
    , resolvingConversationId : Maybe String
    , notificationPermission : String
    , testNotificationCounter : Int
    , billing : Api.Data Api.BillingView
    , settings : Api.Data Api.SettingsView
    , settingsForm : SettingsForm
    , pendingEditId : Maybe String
    , editing : Maybe { id : String, reply : Api.ReplyConfig }
    , verifying : Maybe { id : String, code : String }
    , confirmDisconnect : Maybe String
    , creditsToBuy : Int
    , deleteConfirm : String
    , saving : Bool
    , connectingMeta : Bool
    , notice : Maybe ( String, String )
    }


type alias SettingsForm =
    { notificationsEnabled : Bool
    , emails : List String
    , idleGap : String
    , history : String
    , handoffEmail : Bool
    , handoffWhatsapp : Bool
    , whatsappFrequency : String
    , handoffWebPush : Bool
    , locale : String
    , currency : String
    }


emptySettingsForm : SettingsForm
emptySettingsForm =
    { notificationsEnabled = True
    , emails = [ "" ]
    , idleGap = ""
    , history = ""
    , handoffEmail = False
    , handoffWhatsapp = True
    , whatsappFrequency = "instant"
    , handoffWebPush = True
    , locale = ""
    , currency = ""
    }


isValidEmail : String -> Bool
isValidEmail raw =
    let
        trimmed =
            String.trim raw

        isWhitespace c =
            c == ' ' || c == '\t' || c == '\n' || c == '\u{000D}' || c == '\u{000B}' || c == '\u{000C}'
    in
    String.length trimmed
        <= 254
        && not (String.any isWhitespace trimmed)
        && not (String.contains ".." trimmed)
        && (case String.split "@" trimmed of
                [ local, domain ] ->
                    not (String.isEmpty local)
                        && not (String.isEmpty domain)
                        && String.contains "." domain
                        && not (String.startsWith "." domain)
                        && not (String.endsWith "." domain)

                _ ->
                    False
           )


hasNotificationEmail : List String -> Bool
hasNotificationEmail emails =
    List.any isValidEmail emails


formFromSettings : Api.SettingsView -> SettingsForm
formFromSettings s =
    let
        emails =
            if List.isEmpty s.notifications.emails then
                if String.isEmpty (String.trim s.email) then
                    [ "" ]

                else
                    [ s.email ]

            else
                s.notifications.emails
    in
    { notificationsEnabled = s.notifications.enabled
    , emails = emails
    , idleGap = maybeIntToString s.conversation.idleGapMins
    , history = maybeIntToString s.conversation.maxHistoryMessages
    , handoffEmail = s.notifications.handoffEmail && hasNotificationEmail emails
    , handoffWhatsapp = s.notifications.handoffWhatsapp
    , whatsappFrequency = s.notifications.whatsappFrequency
    , handoffWebPush = s.notifications.handoffWebPush
    , locale = s.locale
    , currency = s.currency
    }


maybeIntToString : Maybe Int -> String
maybeIntToString =
    Maybe.map String.fromInt >> Maybe.withDefault ""


init : Nav.Key -> Tab -> Maybe String -> String -> Maybe String -> ( Model, Cmd Msg )
init key tab maybeEditId notificationPermission initialError =
    let
        model =
            { key = key
            , tab = tab
            , channels = NotAsked
            , conversations = NotAsked
            , conversationsPage = 0
            , includeExpired = False
            , pendingHandoversCount = 0
            , resolvingConversationId = Nothing
            , notificationPermission = notificationPermission
            , testNotificationCounter = 0
            , billing = NotAsked
            , settings = NotAsked
            , settingsForm = emptySettingsForm
            , pendingEditId = maybeEditId
            , editing = Nothing
            , verifying = Nothing
            , confirmDisconnect = Nothing
            , creditsToBuy = 0
            , deleteConfirm = ""
            , saving = False
            , connectingMeta = False
            , notice = Maybe.map (\msg -> ( "error", msg )) initialError
            }

        ( fetchedModel, fetchCmd ) =
            fetchFor tab model
    in
    ( fetchedModel
    , Cmd.batch
        [ Ports.connectEvents True
        , fetchCmd
        ]
    )


fetchConversationsCmd : Int -> Bool -> Cmd Msg
fetchConversationsCmd pageIdx includeExpired =
    Api.getConversations
        { limit = conversationsPageSize
        , offset = max 0 pageIdx * conversationsPageSize
        , includeExpired = includeExpired
        }
        GotConversations


fetchFor : Tab -> Model -> ( Model, Cmd Msg )
fetchFor tab model =
    let
        conversationsCmd =
            if tab == Conversations || RemoteData.isNotAsked model.conversations then
                fetchConversationsCmd model.conversationsPage model.includeExpired

            else
                Cmd.none

        ( settingsCmd, nextSettings ) =
            if RemoteData.isNotAsked model.settings then
                ( Api.getSettings GotSettings, Loading )

            else
                ( Cmd.none, model.settings )

        ( channelsCmd, nextChannels ) =
            if tab == Bots && RemoteData.isNotAsked model.channels then
                ( Api.getWhatsApp GotChannels, Loading )

            else
                ( Cmd.none, model.channels )

        ( billingCmd, nextBilling ) =
            if (tab == Bots || tab == Billing) && RemoteData.isNotAsked model.billing then
                ( Api.getBilling GotBilling, Loading )

            else
                ( Cmd.none, model.billing )
    in
    ( { model
        | settings = nextSettings
        , channels = nextChannels
        , billing = nextBilling
      }
    , Cmd.batch
        [ conversationsCmd
        , settingsCmd
        , channelsCmd
        , billingCmd
        ]
    )


switchTab : Tab -> Maybe String -> Model -> ( Model, Cmd Msg )
switchTab tab maybeEditId model =
    update (SwitchedTo tab maybeEditId) model


resolvePendingEdit : Maybe String -> Api.Data Api.WhatsAppView -> Maybe { id : String, reply : Api.ReplyConfig }
resolvePendingEdit maybeEditId channels =
    case ( maybeEditId, channels ) of
        ( Just targetId, Success { accounts } ) ->
            accounts
                |> List.filter (\a -> a.id == targetId)
                |> List.head
                |> Maybe.map (\a -> { id = a.id, reply = a.reply })

        _ ->
            Nothing



-- UPDATE


type Msg
    = SwitchedTo Tab (Maybe String)
    | GotChannels (Api.Data Api.WhatsAppView)
    | RefreshedChannels (Api.Data Api.WhatsAppView)
    | GotConversations (Api.Data Api.ConversationsPage)
    | RefreshedConversations (Api.Data Api.ConversationsPage)
    | IncomingEvent E.Value
    | ToggleIncludeExpired Bool
    | SetConversationsPage Int
    | ResolveConversation String
    | ResolvedConversation String (Api.Data ())
    | RequestNotificationPermission
    | NotificationPermissionChanged String
    | SendTestNotification
    | StartMetaSignup Api.MetaSignup
    | MetaSignupCame E.Value
    | GotBilling (Api.Data Api.BillingView)
    | RefreshedBilling (Api.Data Api.BillingView)
    | EditReply String Api.ReplyConfig
    | SetEditReply Api.ReplyConfig
    | CancelEdit
    | SaveReply
    | ToggleBotEnabled Api.WhatsAppAccount
    | SavedReply (Api.Data Api.WhatsAppAccount)
    | AskDisconnect String
    | CancelDisconnect
    | ConfirmDisconnect String
    | DisconnectedWhatsApp (Api.Data ())
    | CloseVerify
    | SetVerifyCode String
    | RequestVerifyCode String String
    | RequestedVerifyCode (Api.Data Bool)
    | SubmitVerifyCode String
    | RegisterPhone String
    | VerifiedPhone (Api.Data ())
    | SetCredits String
    | BuyCredits
    | GotOrder (Api.Data Api.Order)
    | PaymentCame Ports.PaymentOutcome
    | GotSettings (Api.Data Api.SettingsView)
    | SetNotificationEmail Int String
    | AddNotificationEmail
    | RemoveNotificationEmail Int
    | SetTiming (SettingsForm -> SettingsForm)
    | SaveTiming
    | SetNotificationsEnabled Bool
    | StartAllNotifications
    | StopAllNotifications
    | SetHandoffEmail Bool
    | SetHandoffWhatsapp Bool
    | SetWhatsappFrequency String
    | SetHandoffWebPush Bool
    | SaveNotifications
    | SetLocaleField String
    | SetCurrencyField String
    | SaveLocale
    | SavedSettings (Api.Data Api.SettingsView)
    | SetDeleteConfirm String
    | CloseAccount
    | AccountClosed (Api.Data ())


update : Msg -> Model -> ( Model, Cmd Msg )
update msg model =
    case msg of
        SwitchedTo tab maybeEditId ->
            let
                nextNotice =
                    if tab /= model.tab || maybeEditId /= Nothing then
                        Nothing

                    else
                        model.notice

                nextEditing =
                    resolvePendingEdit maybeEditId model.channels

                nextModel =
                    { model
                        | tab = tab
                        , pendingEditId = maybeEditId
                        , editing = nextEditing
                        , notice = nextNotice
                        , confirmDisconnect = Nothing
                        , verifying = Nothing
                    }
            in
            fetchFor tab nextModel

        GotChannels result ->
            let
                nextEditing =
                    case model.pendingEditId of
                        Just _ ->
                            resolvePendingEdit model.pendingEditId result

                        Nothing ->
                            model.editing
            in
            ( { model | channels = result, connectingMeta = False, editing = nextEditing }, Cmd.none )

        RefreshedChannels result ->
            case result of
                Success data ->
                    ( { model | channels = Success data }, Cmd.none )

                _ ->
                    ( model, Cmd.none )

        GotConversations result ->
            handleConversationsResult False result model

        RefreshedConversations result ->
            handleConversationsResult True result model

        IncomingEvent raw ->
            case Ports.decodeTenantEvent raw of
                Just evt ->
                    let
                        notifyCmd =
                            if model.notificationPermission == "granted" && webPushEnabled model then
                                case notificationForEvent evt of
                                    Just note ->
                                        Ports.showBrowserNotification note

                                    Nothing ->
                                        Cmd.none

                            else
                                Cmd.none

                        refreshConversationsCmd =
                            Api.getConversations
                                { limit = conversationsPageSize
                                , offset = max 0 model.conversationsPage * conversationsPageSize
                                , includeExpired = model.includeExpired
                                }
                                RefreshedConversations

                        refreshBotsCmd =
                            if model.tab == Bots || evt.kind == "handover" || evt.kind == "updated" then
                                Api.getWhatsApp RefreshedChannels

                            else
                                Cmd.none

                        refreshBillingCmd =
                            if model.tab == Billing then
                                Api.getBilling RefreshedBilling

                            else
                                Cmd.none
                    in
                    ( model
                    , Cmd.batch [ notifyCmd, refreshConversationsCmd, refreshBotsCmd, refreshBillingCmd ]
                    )

                Nothing ->
                    ( model, Cmd.none )

        ToggleIncludeExpired checkedVal ->
            let
                nextModel =
                    { model
                        | includeExpired = checkedVal
                        , conversationsPage = 0
                    }
            in
            ( nextModel, fetchConversationsCmd 0 checkedVal )

        SetConversationsPage nextPage ->
            let
                clamped =
                    max 0 nextPage
            in
            ( { model | conversationsPage = clamped }
            , fetchConversationsCmd clamped model.includeExpired
            )

        ResolveConversation id ->
            ( { model | resolvingConversationId = Just id, notice = Nothing }
            , Api.resolveConversation id (ResolvedConversation id)
            )

        ResolvedConversation id result ->
            case result of
                Success () ->
                    let
                        nextConversations =
                            RemoteData.map
                                (\page ->
                                    { page
                                        | conversations = List.filter (\c -> c.id /= id) page.conversations
                                    }
                                )
                                model.conversations
                    in
                    ( { model
                        | resolvingConversationId = Nothing
                        , conversations = nextConversations
                        , notice = Just ( "success", "Conversation updated." )
                      }
                    , Cmd.batch
                        [ fetchConversationsCmd model.conversationsPage model.includeExpired
                        , Api.getWhatsApp RefreshedChannels
                        ]
                    )

                Failure err ->
                    ( { model
                        | resolvingConversationId = Nothing
                        , notice = Just ( "error", Api.errorMessage err )
                      }
                    , Cmd.none
                    )

                _ ->
                    ( { model | resolvingConversationId = Nothing }, Cmd.none )

        RequestNotificationPermission ->
            ( model, Ports.requestNotificationPermission () )

        NotificationPermissionChanged permission ->
            ( { model | notificationPermission = permission }, Cmd.none )

        SendTestNotification ->
            let
                nextCount =
                    model.testNotificationCounter + 1
            in
            ( { model | testNotificationCounter = nextCount }
            , Ports.showBrowserNotification
                { title = "Test notification"
                , body = "Browser notifications are active for your WhatsApp conversations."
                , tag = "replybots-test-" ++ String.fromInt nextCount
                , url = Route.toPath Route.DashboardConversations
                }
            )

        StartMetaSignup signup ->
            ( { model | connectingMeta = True, notice = Nothing }
            , Ports.openMetaSignup
                { appId = signup.appId
                , configId = signup.configId
                , state = signup.state
                , mode = "signup"
                }
            )

        MetaSignupCame raw ->
            case Ports.decodeMetaSignupOutcome raw of
                Ports.MetaSignupOk ->
                    ( { model
                        | connectingMeta = False
                        , notice = Just ( "success", "WhatsApp Business number connected." )
                      }
                    , Api.getWhatsApp GotChannels
                    )

                Ports.MetaSignupCancelled ->
                    ( { model
                        | connectingMeta = False
                        , notice = Just ( "info", "WhatsApp signup was cancelled." )
                      }
                    , Api.getWhatsApp RefreshedChannels
                    )

                Ports.MetaSignupError errMsg ->
                    ( { model
                        | connectingMeta = False
                        , notice = Just ( "error", errMsg )
                      }
                    , Api.getWhatsApp RefreshedChannels
                    )

        GotBilling result ->
            let
                credits =
                    case result of
                        Success billing ->
                            clamp billing.pricing.minCredits billing.pricing.maxCredits (max model.creditsToBuy billing.pricing.minCredits)

                        _ ->
                            model.creditsToBuy
            in
            ( { model | billing = result, creditsToBuy = credits }, Cmd.none )

        RefreshedBilling result ->
            case result of
                Success billing ->
                    let
                        credits =
                            clamp billing.pricing.minCredits billing.pricing.maxCredits (max model.creditsToBuy billing.pricing.minCredits)
                    in
                    ( { model | billing = Success billing, creditsToBuy = credits }, Cmd.none )

                _ ->
                    ( model, Cmd.none )

        EditReply id reply ->
            ( { model
                | editing = Just { id = id, reply = reply }
                , confirmDisconnect = Nothing
                , notice = Nothing
              }
            , Cmd.none
            )

        SetEditReply reply ->
            ( { model | editing = Maybe.map (\e -> { e | reply = reply }) model.editing }
            , Cmd.none
            )

        CancelEdit ->
            ( { model | editing = Nothing, pendingEditId = Nothing, notice = Nothing }
            , Nav.pushUrl model.key (Route.toPath Route.Dashboard)
            )

        SaveReply ->
            case ( model.editing, model.channels ) of
                ( Just edit, Success { accounts } ) ->
                    case BotEditor.validate edit.reply of
                        Just err ->
                            ( { model | notice = Just ( "error", err ) }, Cmd.none )

                        Nothing ->
                            let
                                name =
                                    accounts
                                        |> List.filter (\a -> a.id == edit.id)
                                        |> List.head
                                        |> Maybe.map .name
                                        |> Maybe.withDefault ""
                            in
                            ( { model | saving = True, notice = Nothing }
                            , Api.updateWhatsApp edit.id
                                { name = name
                                , enabled = edit.reply.enabled
                                , botPrompt = edit.reply.botPrompt
                                , rules = edit.reply.rules
                                }
                                SavedReply
                            )

                _ ->
                    ( model, Cmd.none )

        ToggleBotEnabled account ->
            ( { model | saving = True, notice = Nothing }
            , Api.updateWhatsApp account.id
                { name = account.name
                , enabled = not account.reply.enabled
                , botPrompt = account.reply.botPrompt
                , rules = account.reply.rules
                }
                SavedReply
            )

        SavedReply result ->
            case result of
                Success account ->
                    let
                        wasEditing =
                            model.editing /= Nothing || model.pendingEditId /= Nothing

                        navCmd =
                            if wasEditing then
                                Nav.pushUrl model.key (Route.toPath Route.Dashboard)

                            else
                                Cmd.none
                    in
                    ( { model
                        | saving = False
                        , editing = Nothing
                        , pendingEditId = Nothing
                        , notice = Just ( "success", "Saved." )
                        , channels =
                            RemoteData.map
                                (\c ->
                                    { c
                                        | accounts =
                                            List.map
                                                (\a ->
                                                    if a.id == account.id then
                                                        account

                                                    else
                                                        a
                                                )
                                                c.accounts
                                    }
                                )
                                model.channels
                      }
                    , navCmd
                    )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        AskDisconnect id ->
            ( { model | confirmDisconnect = Just id, verifying = Nothing, notice = Nothing }, Cmd.none )

        CancelDisconnect ->
            ( { model | confirmDisconnect = Nothing }, Cmd.none )

        ConfirmDisconnect id ->
            ( { model | saving = True, notice = Nothing }
            , Api.deleteWhatsApp id DisconnectedWhatsApp
            )

        DisconnectedWhatsApp result ->
            case result of
                Success () ->
                    ( { model
                        | saving = False
                        , confirmDisconnect = Nothing
                        , verifying = Nothing
                        , editing = Nothing
                        , notice = Just ( "success", "WhatsApp number disconnected." )
                      }
                    , Api.getWhatsApp GotChannels
                    )

                Failure err ->
                    ( { model
                        | saving = False
                        , confirmDisconnect = Nothing
                        , notice = Just ( "error", Api.errorMessage err )
                      }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        CloseVerify ->
            ( { model | verifying = Nothing }, Cmd.none )

        SetVerifyCode code ->
            ( { model | verifying = Maybe.map (\v -> { v | code = code }) model.verifying }
            , Cmd.none
            )

        RequestVerifyCode id method ->
            let
                existingCode =
                    case model.verifying of
                        Just v ->
                            if v.id == id then
                                v.code

                            else
                                ""

                        Nothing ->
                            ""
            in
            ( { model
                | saving = True
                , verifying = Just { id = id, code = existingCode }
                , confirmDisconnect = Nothing
                , editing = Nothing
                , notice = Nothing
              }
            , Api.requestWhatsAppCode id method RequestedVerifyCode
            )

        RequestedVerifyCode result ->
            case result of
                Success True ->
                    ( { model
                        | saving = False
                        , verifying = Nothing
                        , notice = Just ( "success", "WhatsApp number verified and registered on Cloud API." )
                      }
                    , Api.getWhatsApp GotChannels
                    )

                Success False ->
                    ( { model
                        | saving = False
                        , notice = Just ( "success", "Verification code requested from Meta. Enter the 6-digit code below." )
                      }
                    , Cmd.none
                    )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        SubmitVerifyCode id ->
            let
                code =
                    model.verifying
                        |> Maybe.map (.code >> String.trim)
                        |> Maybe.withDefault ""
            in
            if String.isEmpty code then
                ( { model | notice = Just ( "error", "Enter the 6-digit verification code sent by Meta." ) }
                , Cmd.none
                )

            else
                ( { model | saving = True, notice = Nothing }
                , Api.verifyWhatsAppCode id code VerifiedPhone
                )

        RegisterPhone id ->
            ( { model | saving = True, notice = Nothing }
            , Api.registerWhatsAppNumber id VerifiedPhone
            )

        VerifiedPhone result ->
            case result of
                Success () ->
                    ( { model
                        | saving = False
                        , verifying = Nothing
                        , notice = Just ( "success", "WhatsApp number verified and registered on Cloud API." )
                      }
                    , Api.getWhatsApp GotChannels
                    )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        SetCredits raw ->
            ( { model | creditsToBuy = String.toInt raw |> Maybe.withDefault model.creditsToBuy }
            , Cmd.none
            )

        BuyCredits ->
            ( { model | saving = True, notice = Nothing }
            , Api.startCheckout model.creditsToBuy GotOrder
            )

        GotOrder result ->
            case result of
                Success order ->
                    ( { model | saving = False }
                    , Ports.openCheckout
                        (E.object
                            [ ( "order_id", E.string order.orderId )
                            , ( "amount", E.int order.amount )
                            , ( "currency", E.string order.currency )
                            , ( "key_id", E.string order.keyId )
                            ]
                        )
                    )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        PaymentCame outcome ->
            if String.isEmpty outcome.signature then
                ( { model
                    | saving = False
                    , notice =
                        Just
                            ( "error"
                            , if String.isEmpty outcome.error then
                                "Payment cancelled."

                              else
                                outcome.error
                            )
                  }
                , Cmd.none
                )

            else
                ( { model
                    | saving = False
                    , notice =
                        Just
                            ( "success"
                            , "Payment received. Your credit balance updates within a few seconds."
                            )
                  }
                , Api.getBilling GotBilling
                )

        GotSettings result ->
            let
                promptCmd =
                    case result of
                        Success settings ->
                            maybePromptWebPush model settings

                        _ ->
                            Cmd.none
            in
            ( { model
                | settings = result
                , settingsForm =
                    case result of
                        Success settings ->
                            formFromSettings settings

                        _ ->
                            model.settingsForm
              }
            , promptCmd
            )

        SetNotificationEmail idx val ->
            let
                form =
                    model.settingsForm

                nextEmails =
                    List.indexedMap
                        (\i e ->
                            if i == idx then
                                val

                            else
                                e
                        )
                        form.emails

                nextHandoffEmail =
                    if hasNotificationEmail nextEmails then
                        form.handoffEmail

                    else
                        False
            in
            ( { model | settingsForm = { form | emails = nextEmails, handoffEmail = nextHandoffEmail } }, Cmd.none )

        AddNotificationEmail ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | emails = form.emails ++ [ "" ] } }, Cmd.none )

        RemoveNotificationEmail idx ->
            let
                form =
                    model.settingsForm

                remaining =
                    List.indexedMap Tuple.pair form.emails
                        |> List.filter (\( i, _ ) -> i /= idx)
                        |> List.map Tuple.second

                nextEmails =
                    if List.isEmpty remaining then
                        [ "" ]

                    else
                        remaining

                nextHandoffEmail =
                    if hasNotificationEmail nextEmails then
                        form.handoffEmail

                    else
                        False
            in
            ( { model | settingsForm = { form | emails = nextEmails, handoffEmail = nextHandoffEmail } }, Cmd.none )

        SetTiming change ->
            ( { model | settingsForm = change model.settingsForm }, Cmd.none )

        SaveTiming ->
            case model.settings of
                Success settings ->
                    let
                        form =
                            model.settingsForm

                        read txt stored =
                            if String.trim txt == "" then
                                Nothing

                            else
                                case String.toInt (String.trim txt) of
                                    Just n ->
                                        Just n

                                    Nothing ->
                                        stored

                        conversation =
                            settings.conversation
                    in
                    ( { model | saving = True, notice = Nothing }
                    , Api.saveConversation
                        { conversation
                            | idleGapMins = read form.idleGap conversation.idleGapMins
                            , maxHistoryMessages = read form.history conversation.maxHistoryMessages
                        }
                        SavedSettings
                    )

                _ ->
                    ( model, Cmd.none )

        SetNotificationsEnabled checked ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | notificationsEnabled = checked } }, Cmd.none )

        StartAllNotifications ->
            let
                form =
                    model.settingsForm

                nextFreq =
                    if form.whatsappFrequency == "off" || String.isEmpty form.whatsappFrequency then
                        "instant"

                    else
                        form.whatsappFrequency
            in
            ( { model
                | settingsForm =
                    { form
                        | notificationsEnabled = True
                        , handoffEmail = hasNotificationEmail form.emails
                        , handoffWhatsapp = True
                        , whatsappFrequency = nextFreq
                        , handoffWebPush = True
                    }
              }
            , Cmd.none
            )

        StopAllNotifications ->
            let
                form =
                    model.settingsForm
            in
            ( { model
                | settingsForm =
                    { form
                        | notificationsEnabled = False
                        , handoffEmail = False
                        , handoffWhatsapp = False
                        , whatsappFrequency = "off"
                        , handoffWebPush = False
                    }
              }
            , Cmd.none
            )

        SetHandoffEmail checked ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | handoffEmail = checked && hasNotificationEmail form.emails } }, Cmd.none )

        SetHandoffWhatsapp checked ->
            let
                form =
                    model.settingsForm

                nextFreq =
                    if not checked then
                        "off"

                    else if form.whatsappFrequency == "off" || String.isEmpty form.whatsappFrequency then
                        "instant"

                    else
                        form.whatsappFrequency
            in
            ( { model | settingsForm = { form | handoffWhatsapp = checked, whatsappFrequency = nextFreq } }, Cmd.none )

        SetWhatsappFrequency freq ->
            let
                form =
                    model.settingsForm
            in
            ( { model
                | settingsForm =
                    { form
                        | whatsappFrequency = freq
                        , handoffWhatsapp = freq /= "off"
                    }
              }
            , Cmd.none
            )

        SetHandoffWebPush checked ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | handoffWebPush = checked } }, Cmd.none )

        SaveNotifications ->
            let
                cleanedEmails =
                    model.settingsForm.emails
                        |> List.map String.trim
                        |> List.filter (not << String.isEmpty)
            in
            ( { model | saving = True, notice = Nothing }
            , Api.saveNotifications
                { enabled = model.settingsForm.notificationsEnabled
                , handoffEmail = model.settingsForm.handoffEmail && hasNotificationEmail cleanedEmails
                , emails = cleanedEmails
                , handoffWhatsapp = model.settingsForm.handoffWhatsapp
                , whatsappFrequency = model.settingsForm.whatsappFrequency
                , handoffWebPush = model.settingsForm.handoffWebPush
                }
                SavedSettings
            )

        SetLocaleField tag ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | locale = tag } }, Cmd.none )

        SetCurrencyField code ->
            let
                form =
                    model.settingsForm
            in
            ( { model | settingsForm = { form | currency = code } }, Cmd.none )

        SaveLocale ->
            ( { model | saving = True, notice = Nothing }
            , Api.saveLocale
                { locale = model.settingsForm.locale
                , currency = model.settingsForm.currency
                }
                SavedSettings
            )

        SavedSettings result ->
            case result of
                Success settings ->
                    ( { model
                        | saving = False
                        , settings = Success settings
                        , settingsForm = formFromSettings settings
                        , notice = Just ( "success", "Saved." )
                      }
                    , maybePromptWebPush model settings
                    )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )

        SetDeleteConfirm value ->
            ( { model | deleteConfirm = value, notice = Nothing }, Cmd.none )

        CloseAccount ->
            ( { model | saving = True, notice = Nothing }
            , Api.deleteAccount (String.trim model.deleteConfirm) AccountClosed
            )

        AccountClosed result ->
            case result of
                Success () ->
                    ( { model | saving = False }, Nav.load "/" )

                Failure err ->
                    ( { model | saving = False, notice = Just ( "error", Api.errorMessage err ) }
                    , Cmd.none
                    )

                _ ->
                    ( model, Cmd.none )


maybePromptWebPush : Model -> Api.SettingsView -> Cmd Msg
maybePromptWebPush model settings =
    if settings.notifications.enabled && settings.notifications.handoffWebPush && model.notificationPermission == "default" then
        Ports.maybePromptNotificationPermission ()

    else
        Cmd.none


webPushEnabled : Model -> Bool
webPushEnabled model =
    case model.settings of
        Success s ->
            s.notifications.enabled && s.notifications.handoffWebPush

        _ ->
            True


handleConversationsResult : Bool -> Api.Data Api.ConversationsPage -> Model -> ( Model, Cmd Msg )
handleConversationsResult silent result model =
    case result of
        Success page ->
            ( { model
                | conversations = Success page
                , pendingHandoversCount = page.pendingHandovers
              }
            , Cmd.none
            )

        _ ->
            if silent then
                ( model, Cmd.none )

            else
                ( { model | conversations = result }, Cmd.none )


notificationForEvent : Ports.TenantEvent -> Maybe { title : String, body : String, tag : String, url : String }
notificationForEvent evt =
    let
        customer =
            if String.isEmpty (String.trim evt.customer) then
                "Customer"

            else
                String.trim evt.customer

        bot =
            String.trim evt.bot

        target =
            if String.isEmpty bot then
                customer

            else
                customer ++ " on " ++ bot

        convUrl =
            Route.toPath Route.DashboardConversations
    in
    case evt.kind of
        "updated" ->
            Nothing

        "safety_reply" ->
            Just
                { title = "Safety-blocked conversation"
                , body =
                    if String.isEmpty bot then
                        customer ++ " sent a new message — mark safe to resume"

                    else
                        customer ++ " sent a new message on " ++ bot ++ " — mark safe to resume"
                , tag = "conv-safety-" ++ evt.conversationId ++ "-" ++ evt.at
                , url = convUrl
                }

        "handover" ->
            Just
                { title = "Handover requested"
                , body = target ++ " needs a human"
                , tag = "conv-handover-" ++ evt.conversationId ++ "-" ++ evt.at
                , url = convUrl
                }

        "reply_failed" ->
            Just
                { title = "Automated reply failed"
                , body = "Check the WhatsApp chat with " ++ target ++ " before replying manually."
                , tag = "reply-failed-" ++ evt.conversationId
                , url = convUrl
                }

        "new_conversation" ->
            Just
                { title = "New conversation"
                , body = target
                , tag = "conv-new-" ++ evt.conversationId ++ "-" ++ evt.at
                , url = convUrl
                }

        _ ->
            Just
                { title = "New reply"
                , body =
                    if String.isEmpty bot then
                        customer ++ " replied"

                    else
                        customer ++ " replied on " ++ bot
                , tag = "conv-reply-" ++ evt.conversationId ++ "-" ++ evt.at
                , url = convUrl
                }


subscriptions : Sub Msg
subscriptions =
    Sub.batch
        [ Ports.paymentOutcome PaymentCame
        , Ports.metaSignupOutcome MetaSignupCame
        , Ports.notificationPermissionChanged NotificationPermissionChanged
        , Ports.incomingEvent IncomingEvent
        ]



-- VIEW


view : Api.Session -> Model -> Html Msg
view session model =
    div [ class "dashboard" ]
        [ h1 [] [ text (greeting session) ]
        , safetyNotice session
        , tabs (pendingHandoverCount model) model.tab
        , case model.notice of
            Just ( kind, message ) ->
                Ui.banner kind message

            Nothing ->
                text ""
        , case model.tab of
            Bots ->
                botsTab model

            Conversations ->
                conversationsTab model

            Billing ->
                billingTab session model

            Settings ->
                settingsTab session model
        ]


pendingHandoverCount : Model -> Int
pendingHandoverCount model =
    model.pendingHandoversCount


safetyNotice : Api.Session -> Html Msg
safetyNotice session =
    if session.safetyStatus == "rejected" then
        Ui.banner "error"
            (Maybe.withDefault
                "AI replies are paused because your account did not pass the safety check. Rule-matched replies still go out."
                session.safetyReason
            )

    else if session.safetyStatus == "pending" || not session.aiReady then
        Ui.banner "info"
            "AI replies are paused while safety checks complete. Rule-matched replies still go out."

    else
        text ""


greeting : Api.Session -> String
greeting session =
    case session.name of
        Just name ->
            "Hello, " ++ name

        Nothing ->
            "Your dashboard"


tabs : Int -> Tab -> Html Msg
tabs handoverCount current =
    let
        conversationsLabel =
            if handoverCount > 0 then
                "Conversations (" ++ String.fromInt handoverCount ++ ")"

            else
                "Conversations"
    in
    ul [ class "tabs" ]
        (List.map
            (\( tab, route, label_ ) ->
                li []
                    [ a
                        [ Route.href route
                        , classList [ ( "tab", True ), ( "is-active", tab == current ) ]
                        ]
                        [ text label_ ]
                    ]
            )
            [ ( Bots, Route.Dashboard, "Bots" )
            , ( Conversations, Route.DashboardConversations, conversationsLabel )
            , ( Billing, Route.DashboardBilling, "Credits" )
            , ( Settings, Route.DashboardSettings, "Settings" )
            ]
        )


replyPill : Bool -> Html msg
replyPill enabled =
    span
        [ classList
            [ ( "pill", True )
            , ( "pill-ok", enabled )
            , ( "pill-warn", not enabled )
            ]
        ]
        [ text
            (if enabled then
                "Active"

             else
                "Paused"
            )
        ]



-- BOTS TAB (WHATSAPP)


botsTab : Model -> Html Msg
botsTab model =
    let
        zeroCreditsBanner =
            case model.billing of
                Success billing ->
                    if billing.metered && billing.balance == 0 then
                        Ui.banner "info"
                            "You have 0 credits left. Buy credits in the Credits tab to start sending WhatsApp auto-replies."

                    else
                        text ""

                _ ->
                    text ""
    in
    section []
        [ zeroCreditsBanner
        , Ui.remote model.channels (whatsappSection model)
        ]


whatsappSection : Model -> Api.WhatsAppView -> Html Msg
whatsappSection model data =
    let
        missingEditNotice =
            case ( model.pendingEditId, model.editing ) of
                ( Just _, Nothing ) ->
                    Ui.colorCard "color-bar-amber"
                        [ h2 [] [ text "Bot not found" ]
                        , p [ class "muted" ]
                            [ text "We couldn't find that WhatsApp bot on your account. It may have been disconnected." ]
                        , div [ class "card-actions" ]
                            [ a [ Route.href Route.Dashboard, class "btn btn-secondary" ]
                                [ text "Back to bots" ]
                            ]
                        ]

                _ ->
                    text ""
    in
    div []
        [ missingEditNotice
        , if List.isEmpty data.accounts then
            Ui.colorCard "color-bar-blue"
                [ h2 [] [ text "WhatsApp Business" ]
                , p [ class "muted" ]
                    [ text "Connect your WhatsApp Business number via Meta Embedded Signup to start replying automatically." ]
                , connectButton model True data.signup
                ]

          else
            div []
                (List.map (accountCard model data.botPresets) data.accounts
                    ++ [ case data.signup of
                            Just _ ->
                                Ui.colorCard "color-bar-blue"
                                    [ h2 [] [ text "Add another number" ]
                                    , p [ class "muted" ]
                                        [ text "Connect an additional WhatsApp Business number through Meta Embedded Signup." ]
                                    , connectButton model False data.signup
                                    ]

                            Nothing ->
                                text ""
                       ]
                )
        ]


connectButton : Model -> Bool -> Maybe Api.MetaSignup -> Html Msg
connectButton model isPrimary maybeSignup =
    case maybeSignup of
        Just signup ->
            div [ class "card-actions" ]
                [ Ui.button
                    { label = "Connect WhatsApp number"
                    , onClick = StartMetaSignup signup
                    , primary = isPrimary
                    , busy = model.connectingMeta || model.saving
                    }
                ]

        Nothing ->
            Ui.banner "info" "WhatsApp signup isn't configured on this deployment."


accountCard : Model -> List Api.BotPreset -> Api.WhatsAppAccount -> Html Msg
accountCard model botPresets account =
    let
        editing =
            case model.editing of
                Just e ->
                    if e.id == account.id then
                        Just e

                    else
                        Nothing

                Nothing ->
                    Nothing
    in
    Ui.colorCard "color-bar-green"
        [ div [ class "bot-card-head" ]
            [ h2 [] [ text account.name ]
            , span [ class "connected-phone" ] [ text account.displayPhoneNumber ]
            , replyPill account.reply.enabled
            ]
        , accountStatsRow account.stats
        , case editing of
            Just edit ->
                div []
                    [ Ui.toggle
                        { id = "reply-enabled-" ++ account.id
                        , label = "Reply automatically to new messages"
                        , checked = edit.reply.enabled
                        , onCheck = \v -> SetEditReply (setEnabled v edit.reply)
                        }
                    , BotEditor.view
                        { idPrefix = "wa-" ++ account.id
                        , presets = List.map toBotEditorPreset botPresets
                        , config = toBotEditorConfig edit.reply
                        , onSelectPreset = \preset -> SetEditReply (applyPreset preset edit.reply)
                        , onChange = \cfg -> SetEditReply (applyBotConfig cfg edit.reply)
                        }
                    , div [ class "card-actions" ]
                        [ Ui.button { label = "Cancel", onClick = CancelEdit, primary = False, busy = False }
                        , Ui.button { label = "Save", onClick = SaveReply, primary = True, busy = model.saving }
                        ]
                    ]

            Nothing ->
                div []
                    [ if String.isEmpty (String.trim account.reply.botPrompt) then
                        text ""

                      else
                        p [ class "bot-card-prompt" ] [ text account.reply.botPrompt ]
                    , if List.isEmpty account.reply.rules then
                        text ""

                      else
                        ul [ class "bot-card-rules" ]
                            (List.map
                                (\rule ->
                                    li [ class "bot-card-rule" ]
                                        [ span [ class "bot-card-rule-match" ] [ text rule.matchRule ]
                                        , span [ class "bot-card-rule-reply" ] [ text rule.replyText ]
                                        ]
                                )
                                account.reply.rules
                            )
                    , if model.confirmDisconnect == Just account.id then
                        div []
                            [ Ui.banner "error" "Disconnect this WhatsApp number? replybots will stop replying on it immediately."
                            , div [ class "card-actions" ]
                                [ Html.button
                                    [ class "btn btn-danger"
                                    , Html.Attributes.type_ "button"
                                    , Html.Attributes.disabled model.saving
                                    , onClick (ConfirmDisconnect account.id)
                                    ]
                                    [ text
                                        (if model.saving then
                                            "Disconnecting…"

                                         else
                                            "Yes, disconnect"
                                        )
                                    ]
                                , Ui.button
                                    { label = "Cancel"
                                    , onClick = CancelDisconnect
                                    , primary = False
                                    , busy = False
                                    }
                                ]
                            ]

                      else
                        div []
                            [ if account.phoneStatus == "needs_activation" then
                                Ui.banner "info" "This number is verified with Meta and ready to activate on Cloud API."

                              else
                                text ""
                            , case model.verifying of
                                Just v ->
                                    if v.id == account.id && account.phoneStatus == "needs_verification" then
                                        verifyPanel model account v.code

                                    else
                                        botCardActions model account

                                Nothing ->
                                    botCardActions model account
                            ]
                    ]
        ]


botCardActions : Model -> Api.WhatsAppAccount -> Html Msg
botCardActions model account =
    let
        statusAction =
            if account.phoneStatus == "needs_activation" then
                [ Ui.button
                    { label = "Activate number"
                    , onClick = RegisterPhone account.id
                    , primary = True
                    , busy = model.saving
                    }
                ]

            else if account.phoneStatus == "needs_verification" then
                [ Ui.button
                    { label = "Send verification code"
                    , onClick = RequestVerifyCode account.id "SMS"
                    , primary = True
                    , busy = model.saving
                    }
                ]

            else
                []
    in
    div [ class "card-actions" ]
        (statusAction
            ++ [ a
                    [ Route.href (Route.DashboardBotEdit account.id)
                    , class "btn btn-secondary"
                    ]
                    [ text "Edit bot" ]
               , Ui.button
                    { label =
                        if account.reply.enabled then
                            "Pause"

                        else
                            "Resume"
                    , onClick = ToggleBotEnabled account
                    , primary = False
                    , busy = model.saving
                    }
               , Html.button
                    [ class "btn btn-danger"
                    , Html.Attributes.type_ "button"
                    , Html.Attributes.disabled model.saving
                    , onClick (AskDisconnect account.id)
                    ]
                    [ text "Disconnect" ]
               ]
        )


verifyPanel : Model -> Api.WhatsAppAccount -> String -> Html Msg
verifyPanel model account code =
    div []
        [ Ui.field
            { id = "verify-code-" ++ account.id
            , label = "6-digit verification code"
            , value = code
            , hint = "Enter the 6-digit code sent by Meta to verify ownership and activate this number on WhatsApp Cloud API."
            , required = False
            , onInput = SetVerifyCode
            }
        , div [ class "card-actions" ]
            [ Ui.button
                { label = "Verify & activate"
                , onClick = SubmitVerifyCode account.id
                , primary = True
                , busy = model.saving
                }
            , Ui.button
                { label = "Call with code instead"
                , onClick = RequestVerifyCode account.id "VOICE"
                , primary = False
                , busy = model.saving
                }
            , Ui.button
                { label = "Close"
                , onClick = CloseVerify
                , primary = False
                , busy = False
                }
            ]
        ]


setEnabled : Bool -> Api.ReplyConfig -> Api.ReplyConfig
setEnabled enabled reply =
    { reply | enabled = enabled }


toBotEditorPreset : Api.BotPreset -> BotEditor.Preset
toBotEditorPreset preset =
    { id = preset.id
    , label = preset.label
    , tag = preset.tag
    , subtitle = ""
    , prompt = preset.prompt
    , rules = preset.rules
    }


toBotEditorConfig : Api.ReplyConfig -> BotEditor.Config
toBotEditorConfig reply =
    { botPrompt = reply.botPrompt
    , rules = reply.rules
    }


applyPreset : BotEditor.Preset -> Api.ReplyConfig -> Api.ReplyConfig
applyPreset preset reply =
    { reply
        | botPrompt = preset.prompt
        , rules = preset.rules
    }


applyBotConfig : BotEditor.Config -> Api.ReplyConfig -> Api.ReplyConfig
applyBotConfig cfg reply =
    { reply
        | botPrompt = cfg.botPrompt
        , rules = cfg.rules
    }


accountStatsRow : Api.AccountStats -> Html Msg
accountStatsRow stats =
    div [ class "bot-stats" ]
        [ div [ class "bot-stat" ]
            [ span [ class "bot-stat-value" ] [ text (String.fromInt stats.activeSessions) ]
            , span [ class "bot-stat-label" ] [ text "Active sessions" ]
            ]
        , div [ class "bot-stat" ]
            [ span [ class "bot-stat-value" ] [ text (String.fromInt stats.creditsUsed) ]
            , span [ class "bot-stat-label" ] [ text "Credits used" ]
            ]
        , if stats.pendingHandovers > 0 then
            a
                [ Route.href Route.DashboardConversations
                , class "bot-stat bot-stat-alert"
                ]
                [ span [ class "bot-stat-value" ] [ text (String.fromInt stats.pendingHandovers) ]
                , span [ class "bot-stat-label" ] [ text "Pending handovers" ]
                ]

          else
            div [ class "bot-stat" ]
                [ span [ class "bot-stat-value" ] [ text "0" ]
                , span [ class "bot-stat-label" ] [ text "Pending handovers" ]
                ]
        ]



-- CONVERSATIONS TAB


conversationsTab : Model -> Html Msg
conversationsTab model =
    section [ class "handovers-section conversations-section" ]
        [ conversationsToolbar model
        , Ui.remote model.conversations (conversationsList model)
        ]


conversationsToolbar : Model -> Html Msg
conversationsToolbar model =
    div [ class "handovers-notify-bar conversations-toolbar" ]
        [ div [ class "conversations-notify-controls" ]
            [ notificationControls model.notificationPermission (webPushEnabled model) ]
        , label [ class "conversations-expired-toggle" ]
            [ input
                [ type_ "checkbox"
                , checked model.includeExpired
                , onCheck ToggleIncludeExpired
                ]
                []
            , span [] [ text "Show expired" ]
            ]
        ]


notificationControls : String -> Bool -> Html Msg
notificationControls permission webPushOn =
    if not webPushOn then
        div [ class "conversations-notify-row" ]
            [ span [ class "pill pill-muted" ] [ text "Browser notifications paused in Settings" ]
            , a [ Route.href Route.DashboardSettings, class "btn btn-secondary btn-sm" ]
                [ text "Notification settings" ]
            ]

    else
        case permission of
            "default" ->
                div [ class "conversations-notify-row" ]
                    [ span [ class "muted" ] [ text "Get notified in your browser for new conversations, replies, and handovers." ]
                    , Html.button
                        [ class "btn btn-secondary"
                        , type_ "button"
                        , onClick RequestNotificationPermission
                        ]
                        [ text "Enable browser notifications" ]
                    ]

            "granted" ->
                div [ class "conversations-notify-row" ]
                    [ span [ class "pill pill-ok" ] [ text "Browser notifications on" ]
                    , Html.button
                        [ class "btn btn-secondary btn-sm"
                        , type_ "button"
                        , onClick SendTestNotification
                        ]
                        [ text "Test notification" ]
                    ]

            "denied" ->
                span [ class "muted" ] [ text "Browser notifications blocked in browser settings" ]

            _ ->
                text ""


type alias AccountGroup =
    { accountId : String
    , accountName : String
    , displayPhoneNumber : String
    , items : List Api.Conversation
    }


groupByAccount : List Api.Conversation -> List AccountGroup
groupByAccount conversations =
    let
        step conv acc =
            case acc of
                [] ->
                    [ { accountId = conv.accountId
                      , accountName = conv.accountName
                      , displayPhoneNumber = conv.displayPhoneNumber
                      , items = [ conv ]
                      }
                    ]

                _ ->
                    if List.any (\g -> g.accountId == conv.accountId) acc then
                        List.map
                            (\g ->
                                if g.accountId == conv.accountId then
                                    { g | items = g.items ++ [ conv ] }

                                else
                                    g
                            )
                            acc

                    else
                        acc
                            ++ [ { accountId = conv.accountId
                                 , accountName = conv.accountName
                                 , displayPhoneNumber = conv.displayPhoneNumber
                                 , items = [ conv ]
                                 }
                               ]
    in
    List.foldl step [] conversations


conversationsList : Model -> Api.ConversationsPage -> Html Msg
conversationsList model page =
    if List.isEmpty page.conversations then
        Ui.colorCard "color-bar-green"
            [ h2 [] [ text "No conversations yet" ]
            , p [ class "muted" ]
                [ text "Active WhatsApp conversations, handovers, and ignored chats will appear here grouped by number." ]
            ]

    else
        let
            groups =
                groupByAccount page.conversations
        in
        div [ class "conversations-groups" ]
            (List.map (conversationGroup model) groups
                ++ [ paginationControls model page ]
            )


conversationGroup : Model -> AccountGroup -> Html Msg
conversationGroup model group =
    let
        headingName =
            if String.isEmpty (String.trim group.accountName) then
                if String.isEmpty (String.trim group.displayPhoneNumber) then
                    "WhatsApp number"

                else
                    group.displayPhoneNumber

            else
                group.accountName

        showPhone =
            not (String.isEmpty (String.trim group.displayPhoneNumber))
                && group.displayPhoneNumber
                /= headingName
    in
    div [ class "conversation-group" ]
        [ div [ class "conversation-group-head" ]
            [ h2 [ class "conversation-group-title" ] [ text headingName ]
            , if showPhone then
                span [ class "connected-phone" ] [ text group.displayPhoneNumber ]

              else
                text ""
            ]
        , div [ class "handovers-list" ]
            (List.map (conversationCard model) group.items)
        ]


conversationCard : Model -> Api.Conversation -> Html Msg
conversationCard model conv =
    let
        resolving =
            model.resolvingConversationId == Just conv.id

        waHref =
            conv.customerPhone
                |> Maybe.andThen waMeUrl

        barClass =
            case conv.status of
                Just "handover" ->
                    "color-bar-amber"

                Just "active" ->
                    "color-bar-green"

                Just "ignored_safety" ->
                    "color-bar-red"

                _ ->
                    "color-bar-muted"

        activityTimestamp =
            case conv.signaledAt of
                Just ts ->
                    if not (String.isEmpty ts) && conv.status == Just "handover" then
                        ts

                    else
                        conv.lastInboundAt

                Nothing ->
                    conv.lastInboundAt
    in
    Ui.colorCard barClass
        [ div [ class "handover-head" ]
            [ div [ class "handover-customer" ]
                [ h3 [] [ text (customerLabel conv) ]
                , case ( conv.customerName, conv.customerPhone ) of
                    ( Just _, Just phone ) ->
                        if not (String.isEmpty (String.trim phone)) then
                            span [ class "connected-phone" ] [ text phone ]

                        else
                            text ""

                    _ ->
                        text ""
                ]
            , statusBadge conv.status
            ]
        , div [ class "handover-meta" ]
            [ if String.isEmpty activityTimestamp then
                text ""

              else
                span [ class "muted" ] [ text (formatTimestamp activityTimestamp) ]
            , case conv.status of
                Just "handover" ->
                    span [ class "muted" ] [ text (formatReason conv.reason) ]

                Just "ignored" ->
                    span [ class "muted" ] [ text "User-initiated" ]

                Just "ignored_safety" ->
                    span [ class "muted" ] [ text "Safety violation" ]

                _ ->
                    case conv.reason of
                        Just _ ->
                            span [ class "muted" ] [ text (formatReason conv.reason) ]

                        Nothing ->
                            text ""
            , if conv.holdingRepliesSent > 0 then
                span [ class "muted" ]
                    [ text
                        (String.fromInt conv.holdingRepliesSent
                            ++ (if conv.holdingRepliesSent == 1 then
                                    " holding reply sent"

                                else
                                    " holding replies sent"
                               )
                        )
                    ]

              else
                text ""
            ]
        , div [ class "card-actions" ]
            [ case waHref of
                Just url ->
                    a
                        [ Html.Attributes.href url
                        , Html.Attributes.target "_blank"
                        , Html.Attributes.rel "noopener noreferrer"
                        , class "btn btn-primary"
                        ]
                        [ text "Open in WhatsApp" ]

                Nothing ->
                    text ""
            , case conv.status of
                Just "handover" ->
                    Ui.button
                        { label =
                            if resolving then
                                "Resolving…"

                            else
                                "Mark resolved"
                        , onClick = ResolveConversation conv.id
                        , primary = False
                        , busy = resolving
                        }

                Just "ignored" ->
                    Ui.button
                        { label =
                            if resolving then
                                "Resetting…"

                            else
                                "Reset chat"
                        , onClick = ResolveConversation conv.id
                        , primary = False
                        , busy = resolving
                        }

                Just "ignored_safety" ->
                    Ui.button
                        { label =
                            if resolving then
                                "Marking safe…"

                            else
                                "Mark safe"
                        , onClick = ResolveConversation conv.id
                        , primary = False
                        , busy = resolving
                        }

                _ ->
                    text ""
            ]
        ]


statusBadge : Maybe String -> Html msg
statusBadge maybeStatus =
    case maybeStatus of
        Just "handover" ->
            span [ class "pill pill-warn" ] [ text "Handover" ]

        Just "active" ->
            span [ class "pill pill-ok" ] [ text "Active" ]

        Just "ignored" ->
            span [ class "pill pill-muted", Html.Attributes.title "User-initiated" ] [ text "Ignored" ]

        Just "ignored_safety" ->
            span [ class "pill pill-danger", Html.Attributes.title "Safety violation" ] [ text "Ignored (safety)" ]

        _ ->
            text ""


paginationControls : Model -> Api.ConversationsPage -> Html Msg
paginationControls model page =
    if page.total <= page.limit then
        text ""

    else
        let
            count =
                List.length page.conversations

            fromIdx =
                if count == 0 then
                    0

                else
                    page.offset + 1

            toIdx =
                page.offset + count
        in
        div [ class "conversations-pagination" ]
            [ Html.button
                [ class "btn btn-secondary"
                , type_ "button"
                , Html.Attributes.disabled (page.offset <= 0)
                , onClick (SetConversationsPage (model.conversationsPage - 1))
                ]
                [ text "Previous" ]
            , span [ class "muted conversations-pagination-info" ]
                [ text ("Showing " ++ String.fromInt fromIdx ++ "–" ++ String.fromInt toIdx ++ " of " ++ String.fromInt page.total) ]
            , Html.button
                [ class "btn btn-secondary"
                , type_ "button"
                , Html.Attributes.disabled (not page.hasMore)
                , onClick (SetConversationsPage (model.conversationsPage + 1))
                ]
                [ text "Next" ]
            ]


customerLabel : Api.Conversation -> String
customerLabel conv =
    case conv.customerName of
        Just name ->
            if not (String.isEmpty (String.trim name)) then
                String.trim name

            else
                Maybe.withDefault "Unknown customer" conv.customerPhone

        Nothing ->
            case conv.customerPhone of
                Just phone ->
                    if not (String.isEmpty (String.trim phone)) then
                        String.trim phone

                    else
                        "Unknown customer"

                Nothing ->
                    "Unknown customer"


waMeUrl : String -> Maybe String
waMeUrl phone =
    let
        digits =
            String.filter Char.isDigit phone
    in
    if String.isEmpty digits then
        Nothing

    else
        Just ("https://wa.me/" ++ digits)


formatReason : Maybe String -> String
formatReason maybeReason =
    case maybeReason of
        Just "money_word" ->
            "Pricing / money"

        Just "commitment" ->
            "Commitment"

        Just "length" ->
            "Draft length"

        Just "requested_human" ->
            "Requested human"

        Just "human_replied" ->
            "Human replied"

        Just other ->
            if String.isEmpty (String.trim other) then
                "Requested human"

            else
                String.replace "_" " " other

        Nothing ->
            "Requested human"


formatTimestamp : String -> String
formatTimestamp iso =
    iso
        |> String.replace "T" " "
        |> String.left 16



-- CREDITS TAB


billingTab : Api.Session -> Model -> Html Msg
billingTab session model =
    Ui.remote model.billing <|
        \billing ->
            let
                unitPrice =
                    Api.unitPriceFor billing.currency billing.pricing
            in
            section []
                [ Ui.colorCard "color-bar-amber"
                    [ h2 [] [ text "Balance" ]
                    , p [ class "balance" ]
                        [ text (Format.count session.locale billing.balance ++ " credits") ]
                    , p [ class "muted" ]
                        [ text
                            (Format.count session.locale billing.repliesUsed
                                ++ " replies used so far · 1 credit = 1 reply."
                            )
                        ]
                    , if billing.metered && billing.balance == 0 then
                        Ui.banner "info"
                            "You have 0 credits left. Buy credits to start sending WhatsApp auto-replies."

                      else
                        text ""
                    ]
                , if billing.metered then
                    Ui.colorCard "color-bar-blue"
                        [ h2 [] [ text "Buy credits" ]
                        , p []
                            [ text
                                (Format.milliRate session.locale billing.currency unitPrice
                                    ++ " per reply."
                                )
                            ]
                        , div [ class "credit-picker" ]
                            [ Html.input
                                [ Html.Attributes.type_ "range"
                                , Html.Attributes.min (String.fromInt billing.pricing.minCredits)
                                , Html.Attributes.max (String.fromInt billing.pricing.maxCredits)
                                , Html.Attributes.step (String.fromInt billing.pricing.minCredits)
                                , Html.Attributes.value (String.fromInt model.creditsToBuy)
                                , Html.Events.onInput SetCredits
                                , class "credit-slider"
                                , Html.Attributes.attribute "aria-label" "Number of credits to buy"
                                ]
                                []
                            , Html.input
                                [ Html.Attributes.type_ "number"
                                , Html.Attributes.min (String.fromInt billing.pricing.minCredits)
                                , Html.Attributes.max (String.fromInt billing.pricing.maxCredits)
                                , Html.Attributes.step (String.fromInt billing.pricing.minCredits)
                                , Html.Attributes.value (String.fromInt model.creditsToBuy)
                                , Html.Events.onInput SetCredits
                                , class "credit-input"
                                , Html.Attributes.attribute "aria-label" "Credits to buy"
                                ]
                                []
                            ]
                        , p [ class "credit-total" ]
                            [ text
                                (Format.count session.locale model.creditsToBuy
                                    ++ " credits for "
                                    ++ Format.money session.locale
                                        billing.currency
                                        (totalFor model.creditsToBuy unitPrice)
                                )
                            ]
                        , Ui.button
                            { label = "Buy credits"
                            , onClick = BuyCredits
                            , primary = True
                            , busy = model.saving
                            }
                        ]

                  else
                    Ui.card
                        [ h2 [] [ text "Complimentary account" ]
                        , p [] [ text "You're not charged for replies, and there's nothing to buy." ]
                        ]
                , if List.isEmpty billing.ledger then
                    text ""

                  else
                    Ui.colorCard "color-bar-violet"
                        [ h2 [] [ text "Invoices" ]
                        , ul [ class "ledger" ]
                            (List.map
                                (\credit ->
                                    li []
                                        [ span []
                                            [ text
                                                (Format.count session.locale credit.amount
                                                    ++ " credits"
                                                )
                                            ]
                                        , if String.isEmpty credit.grantedAt then
                                            text ""

                                          else
                                            span [ class "muted" ] [ text (String.left 10 credit.grantedAt) ]
                                        , a
                                            [ Html.Attributes.href ("/api/billing/invoices/" ++ credit.id)
                                            , Html.Attributes.download ("invoice-" ++ credit.id ++ ".html")
                                            , class "btn btn-secondary"
                                            ]
                                            [ text "Download invoice" ]
                                        ]
                                )
                                billing.ledger
                            )
                        ]
                ]


totalFor : Int -> Int -> Int
totalFor credits milliPrice =
    (credits * milliPrice + 500) // 1000



-- SETTINGS TAB


settingsTab : Api.Session -> Model -> Html Msg
settingsTab session model =
    let
        accountEmail =
            case model.settings of
                Success s ->
                    s.email

                _ ->
                    session.email

        hasEmail =
            not (String.isEmpty (String.trim accountEmail))

        confirmTarget =
            if hasEmail then
                accountEmail

            else
                "DELETE"

        confirmed =
            if hasEmail then
                String.toLower (String.trim model.deleteConfirm)
                    == String.toLower accountEmail
                    || String.toUpper (String.trim model.deleteConfirm)
                    == "DELETE"

            else
                String.toUpper (String.trim model.deleteConfirm) == "DELETE"
    in
    section []
        [ Ui.remote model.settings
            (\settings ->
                div []
                    [ timingCard model settings
                    , notificationsCard model
                    , localeCard model
                    ]
            )
        , Ui.card
            [ h2 [] [ text "Close your account" ]
            , p []
                [ text "Deletes your settings, your connected WhatsApp numbers, and your message metadata. Payment records are kept with your account identifier removed, because tax and dispute rules require it. This cannot be undone." ]
            , Ui.field
                { id = "confirm_email"
                , label = "Type " ++ confirmTarget ++ " to confirm"
                , value = model.deleteConfirm
                , hint = ""
                , required = False
                , onInput = SetDeleteConfirm
                }
            , div [ class "card-actions" ]
                [ Html.button
                    [ class "btn btn-danger"
                    , Html.Attributes.type_ "button"
                    , Html.Attributes.disabled (not confirmed || model.saving)
                    , onClick CloseAccount
                    ]
                    [ text
                        (if model.saving then
                            "Closing…"

                         else
                            "Close my account permanently"
                        )
                    ]
                ]
            ]
        ]


timingCard : Model -> Api.SettingsView -> Html Msg
timingCard model settings =
    let
        c =
            settings.conversation

        form =
            model.settingsForm
    in
    Ui.colorCard "color-bar-green"
        [ h2 [] [ text "Conversation timing" ]
        , p [ class "muted" ]
            [ text "How replybots decides where one conversation ends and the next begins." ]
        , Ui.field
            { id = "idle_gap_mins"
            , label = "Minutes of silence before a new conversation"
            , value = form.idleGap
            , hint =
                "After this long without a message, the next message starts a new conversation with no earlier context. Default is "
                    ++ String.fromInt c.defaults.idleGapMins
                    ++ " minutes. Leave empty to use the default."
            , required = False
            , onInput = \v -> SetTiming (\f -> { f | idleGap = v })
            }
        , Ui.field
            { id = "max_history_messages"
            , label = "Recent messages sent to the AI"
            , value = form.history
            , hint =
                "How many recent messages the AI reads before replying ("
                    ++ String.fromInt c.min.maxHistoryMessages
                    ++ "–"
                    ++ String.fromInt c.max.maxHistoryMessages
                    ++ "). Default is "
                    ++ String.fromInt c.defaults.maxHistoryMessages
                    ++ ". Leave empty to use the default."
            , required = False
            , onInput = \v -> SetTiming (\f -> { f | history = v })
            }
        , div [ class "card-actions" ]
            [ Ui.button
                { label = "Save timing"
                , onClick = SaveTiming
                , primary = True
                , busy = model.saving
                }
            ]
        ]


notificationsCard : Model -> Html Msg
notificationsCard model =
    let
        form =
            model.settingsForm

        emailRows =
            List.indexedMap
                (\idx addr ->
                    let
                        fieldId =
                            "notification_email_" ++ String.fromInt idx
                    in
                    div [ class "email-row" ]
                        [ Ui.fieldWith
                            { id = fieldId
                            , label =
                                if idx == 0 then
                                    "Notification email"

                                else
                                    "Additional email #" ++ String.fromInt (idx + 1)
                            , inputType = "email"
                            , value = addr
                            , hint = ""
                            , required = False
                            , onInput = SetNotificationEmail idx
                            }
                        , Html.button
                            [ class "btn btn-ghost"
                            , Html.Attributes.type_ "button"
                            , onClick (RemoveNotificationEmail idx)
                            ]
                            [ text "Remove" ]
                        ]
                )
                form.emails

        hasEmail =
            hasNotificationEmail form.emails

        emailEnabled =
            form.handoffEmail && hasEmail

        webPushStatus =
            case model.notificationPermission of
                "default" ->
                    div [ class "notify-channel-inline" ]
                        [ Html.button
                            [ class "btn btn-secondary btn-sm"
                            , Html.Attributes.type_ "button"
                            , onClick RequestNotificationPermission
                            ]
                            [ text "Allow in browser" ]
                        ]

                "granted" ->
                    if form.notificationsEnabled && form.handoffWebPush then
                        div [ class "notify-channel-inline" ]
                            [ Html.button
                                [ class "btn btn-secondary btn-sm"
                                , Html.Attributes.type_ "button"
                                , onClick SendTestNotification
                                ]
                                [ text "Test notification" ]
                            ]

                    else
                        div [ class "notify-channel-inline" ]
                            [ span [ class "hint" ] [ text "Browser permission granted (paused while disabled)." ] ]

                "denied" ->
                    div [ class "notify-channel-inline" ]
                        [ span [ class "hint hint-warn" ] [ text "Blocked in browser settings" ] ]

                _ ->
                    text ""
    in
    Ui.colorCard "color-bar-violet"
        [ h2 [] [ text "Notifications" ]
        , div [ class "notify-master-row" ]
            [ Ui.toggle
                { id = "notifications_enabled"
                , label = "Enable notifications"
                , checked = form.notificationsEnabled
                , onCheck = SetNotificationsEnabled
                }
            , div [ class "notify-master-actions" ]
                [ Html.button
                    [ class "btn btn-secondary btn-sm"
                    , Html.Attributes.type_ "button"
                    , onClick StartAllNotifications
                    ]
                    [ text "Start all" ]
                , Html.button
                    [ class "btn btn-secondary btn-sm"
                    , Html.Attributes.type_ "button"
                    , onClick StopAllNotifications
                    ]
                    [ text "Stop all" ]
                ]
            ]
        , if form.notificationsEnabled then
            text ""

          else
            p [ class "hint hint-warn" ]
                [ text "All notifications (Email, WhatsApp, and Web push) are paused. Save to apply." ]
        , div
            [ classList
                [ ( "notify-channels", True )
                , ( "is-paused", not form.notificationsEnabled )
                ]
            ]
            [ div
                [ classList
                    [ ( "notify-channel", True )
                    , ( "is-muted", not emailEnabled )
                    ]
                ]
                [ Ui.toggleWith
                    { id = "handoff_email"
                    , label = "Email"
                    , checked = emailEnabled
                    , disabled = not hasEmail
                    , onCheck = SetHandoffEmail
                    }
                , p [ class "hint" ]
                    [ text "Sends an email alert when replybots hands a WhatsApp conversation over to your team." ]
                , if hasEmail then
                    text ""

                  else
                    p [ class "hint hint-warn" ]
                        [ text "Add an email address to enable email notifications." ]
                , div [ class "email-list" ] emailRows
                , div [ class "card-actions" ]
                    [ Html.button
                        [ class "btn btn-secondary"
                        , Html.Attributes.type_ "button"
                        , onClick AddNotificationEmail
                        ]
                        [ text "+ Add email" ]
                    ]
                ]
            , div
                [ classList
                    [ ( "notify-channel", True )
                    , ( "is-muted", not form.handoffWhatsapp )
                    ]
                ]
                [ Ui.toggle
                    { id = "handoff_whatsapp"
                    , label = "WhatsApp"
                    , checked = form.handoffWhatsapp
                    , onCheck = SetHandoffWhatsapp
                    }
                , p [ class "hint" ]
                    [ text "Sends WhatsApp notifications to your connected WhatsApp number(s) when chats need attention. Customer message bodies are never included." ]
                , div [ class "field" ]
                    [ Html.label [ Html.Attributes.for "whatsapp_frequency" ] [ text "Notification frequency" ]
                    , Html.select
                        [ Html.Attributes.id "whatsapp_frequency"
                        , Html.Attributes.value form.whatsappFrequency
                        , Html.Events.onInput SetWhatsappFrequency
                        ]
                        [ Html.option [ Html.Attributes.value "instant", Html.Attributes.selected (form.whatsappFrequency == "instant") ] [ text "Instant (every handover)" ]
                        , Html.option [ Html.Attributes.value "hourly", Html.Attributes.selected (form.whatsappFrequency == "hourly") ] [ text "Hourly digest" ]
                        , Html.option [ Html.Attributes.value "daily", Html.Attributes.selected (form.whatsappFrequency == "daily") ] [ text "Daily digest" ]
                        , Html.option [ Html.Attributes.value "off", Html.Attributes.selected (form.whatsappFrequency == "off") ] [ text "Off" ]
                        ]
                    ]
                ]
            , div
                [ classList
                    [ ( "notify-channel", True )
                    , ( "is-muted", not form.handoffWebPush )
                    ]
                ]
                [ Ui.toggle
                    { id = "handoff_web_push"
                    , label = "Web push (browser notifications)"
                    , checked = form.handoffWebPush
                    , onCheck = SetHandoffWebPush
                    }
                , p [ class "hint" ]
                    [ text "Shows live browser alerts for conversations, replies, failed replies, and handovers while the dashboard is open." ]
                , webPushStatus
                ]
            ]
        , div [ class "card-actions" ]
            [ Ui.button
                { label = "Save notifications"
                , onClick = SaveNotifications
                , primary = True
                , busy = model.saving
                }
            ]
        ]


localeCard : Model -> Html Msg
localeCard model =
    let
        locales =
            [ "en-IN", "en-US" ]

        currencies =
            [ "INR", "USD" ]
    in
    Ui.colorCard "color-bar-amber"
        [ h2 [] [ text "Language and currency" ]
        , p [ class "muted" ]
            [ text "What your dashboard and invoices use." ]
        , div [ class "field" ]
            [ Html.label [] [ text "Language" ]
            , div [ class "choice-row" ]
                (List.map
                    (\tag ->
                        Html.button
                            [ classList [ ( "choice", True ), ( "is-selected", model.settingsForm.locale == tag ) ]
                            , Html.Attributes.type_ "button"
                            , onClick (SetLocaleField tag)
                            ]
                            [ text tag ]
                    )
                    locales
                )
            ]
        , div [ class "field" ]
            [ Html.label [] [ text "Currency" ]
            , div [ class "choice-row" ]
                (List.map
                    (\code ->
                        Html.button
                            [ classList [ ( "choice", True ), ( "is-selected", model.settingsForm.currency == code ) ]
                            , Html.Attributes.type_ "button"
                            , onClick (SetCurrencyField code)
                            ]
                            [ text code ]
                    )
                    currencies
                )
            ]
        , p [ class "hint" ]
            [ text "Changing currency changes what you're billed in from your next purchase. Credits you already hold keep their value." ]
        , div [ class "card-actions" ]
            [ Ui.button
                { label = "Save language"
                , onClick = SaveLocale
                , primary = True
                , busy = model.saving
                }
            ]
        ]
