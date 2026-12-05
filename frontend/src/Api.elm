module Api exposing
    ( AccountStats
    , ApiError(..)
    , Basics
    , BillingView
    , Bootstrap
    , BotPreset
    , Conversation
    , ConversationBounds
    , ConversationSettings
    , ConversationsPage
    , CreditEntry
    , Data
    , DemoConfig
    , DemoPersona
    , DemoReply
    , Handover
    , MetaSignup
    , NotificationSettings
    , Order
    , Pricing
    , ReplyConfig
    , Session
    , SettingsView
    , StaticRule
    , WhatsAppAccount
    , WhatsAppView
    , WizardView
    , channelsDone
    , completeWizard
    , delete
    , deleteAccount
    , deleteWhatsApp
    , demoChat
    , emptyBasics
    , encodeStaticRule
    , errorMessage
    , get
    , getBilling
    , getBootstrap
    , getConversations
    , getHandovers
    , getSettings
    , getWhatsApp
    , getWizard
    , isUnauthenticated
    , logout
    , post
    , put
    , registerWhatsAppNumber
    , requestWhatsAppCode
    , resolveConversation
    , resolveHandover
    , saveBasics
    , saveConversation
    , saveEmail
    , saveLocale
    , saveNotifications
    , startCheckout
    , startWhatsAppLogin
    , staticRuleDecoder
    , stepWizard
    , unitPriceFor
    , updateWhatsApp
    , verifyWhatsAppCode
    )

{-| The single place that knows the shape of `/api/*`.

Two conventions the whole module rests on:

**Cookies are the credential.** The SPA and the worker are always on the same
origin, so the `HttpOnly` session cookie set by `/whatsapp/signup/callback` travels on
every request automatically. There is no token to store, attach or refresh,
and nothing here reads or writes `document.cookie`.

**Every mutation carries `X-Replybots-Request`.** The cookie is
`SameSite=Lax`, which already stops a cross-site form post, and a custom
header can't be set cross-origin without a preflight the worker never grants.
That pair replaces the CSRF token the old HTML forms posted. [`post`], [`put`]
and [`delete`] set it; [`get`] doesn't need it.

Errors decode the worker's `{"error": {"code", "message"}}` envelope, because
`Http.Error` on its own would reduce a useful "Connect a WhatsApp number to
continue." to `BadStatus 400`. See [`ApiError`].

-}

import Dict exposing (Dict)
import Http
import Json.Decode as D exposing (Decoder)
import Json.Encode as E
import RemoteData exposing (RemoteData)



-- ERRORS


{-| What can go wrong with a call.

`Fault` is the worker answering in its own words — show `message` to the
user as-is. `Unauthenticated` is a 401, which the app treats as "the session
is gone, render the login page" rather than as an error to display.
`Transport` is everything else: offline, DNS, a 500 with no envelope.

-}
type ApiError
    = Fault { code : String, message : String }
    | Unauthenticated
    | Transport Http.Error


{-| Remote data whose failure carries our error type rather than `Http.Error`.
-}
type alias Data a =
    RemoteData ApiError a


{-| Human-readable text for an error, for rendering in a banner.
-}
errorMessage : ApiError -> String
errorMessage err =
    case err of
        Fault { message } ->
            message

        Unauthenticated ->
            "Your session has expired. Sign in again to continue."

        Transport (Http.BadStatus code) ->
            "The server returned an unexpected error (" ++ String.fromInt code ++ ")."

        Transport Http.NetworkError ->
            "Couldn't reach the server. Check your connection and try again."

        Transport Http.Timeout ->
            "That took too long. Try again."

        Transport (Http.BadBody detail) ->
            "The server sent something we couldn't read. " ++ detail

        Transport (Http.BadUrl url) ->
            "Tried to call an invalid URL: " ++ url


{-| True when the failure means "not signed in", which callers handle by
routing to the login page instead of showing a message.
-}
isUnauthenticated : ApiError -> Bool
isUnauthenticated err =
    err == Unauthenticated



-- REQUESTS


requestHeader : Http.Header
requestHeader =
    Http.header "X-Replybots-Request" "1"


expectJson : (Data a -> msg) -> Decoder a -> Http.Expect msg
expectJson toMsg decoder =
    Http.expectStringResponse (RemoteData.fromResult >> toMsg) <|
        \response ->
            case response of
                Http.BadUrl_ url ->
                    Err (Transport (Http.BadUrl url))

                Http.Timeout_ ->
                    Err (Transport Http.Timeout)

                Http.NetworkError_ ->
                    Err (Transport Http.NetworkError)

                Http.BadStatus_ metadata body ->
                    if metadata.statusCode == 401 then
                        Err Unauthenticated

                    else
                        case D.decodeString faultDecoder body of
                            Ok fault ->
                                Err (Fault fault)

                            Err _ ->
                                Err (Transport (Http.BadStatus metadata.statusCode))

                Http.GoodStatus_ _ body ->
                    let
                        payload =
                            if String.trim body == "" then
                                "{}"

                            else
                                body
                    in
                    case D.decodeString decoder payload of
                        Ok value ->
                            Ok value

                        Err err ->
                            Err (Transport (Http.BadBody (D.errorToString err)))


faultDecoder : Decoder { code : String, message : String }
faultDecoder =
    D.field "error"
        (D.map2 (\c m -> { code = c, message = m })
            (D.field "code" D.string)
            (D.field "message" D.string)
        )


get : String -> Decoder a -> (Data a -> msg) -> Cmd msg
get path decoder toMsg =
    Http.request
        { method = "GET"
        , headers = []
        , url = path
        , body = Http.emptyBody
        , expect = expectJson toMsg decoder
        , timeout = Nothing
        , tracker = Nothing
        }


post : String -> E.Value -> Decoder a -> (Data a -> msg) -> Cmd msg
post path body decoder toMsg =
    mutate "POST" path body decoder toMsg


put : String -> E.Value -> Decoder a -> (Data a -> msg) -> Cmd msg
put path body decoder toMsg =
    mutate "PUT" path body decoder toMsg


delete : String -> E.Value -> Decoder a -> (Data a -> msg) -> Cmd msg
delete path body decoder toMsg =
    mutate "DELETE" path body decoder toMsg


mutate : String -> String -> E.Value -> Decoder a -> (Data a -> msg) -> Cmd msg
mutate method path body decoder toMsg =
    Http.request
        { method = method
        , headers = [ requestHeader ]
        , url = path
        , body = Http.jsonBody body
        , expect = expectJson toMsg decoder
        , timeout = Nothing
        , tracker = Nothing
        }



-- BOOTSTRAP


{-| Everything the app needs for its first frame, in one request.
-}
type alias Bootstrap =
    { pricing : Pricing
    , demo : DemoConfig
    , session : Maybe Session
    }


type alias Pricing =
    { minCredits : Int
    , maxCredits : Int
    , unitPriceMilli : Dict String Int
    , defaultCurrency : String
    }


unitPriceFor : String -> Pricing -> Int
unitPriceFor currency pricing =
    case Dict.get currency pricing.unitPriceMilli of
        Just price ->
            price

        Nothing ->
            Dict.get pricing.defaultCurrency pricing.unitPriceMilli
                |> Maybe.withDefault 0


type alias DemoConfig =
    { enabled : Bool
    , maxUserTurns : Int
    , idleTimeoutSecs : Int
    , personas : List DemoPersona
    }


type alias StaticRule =
    { matchRule : String
    , replyText : String
    }


staticRuleDecoder : Decoder StaticRule
staticRuleDecoder =
    D.map2 StaticRule
        (D.field "match_rule" D.string)
        (D.field "reply_text" D.string)


encodeStaticRule : StaticRule -> E.Value
encodeStaticRule rule =
    E.object
        [ ( "match_rule", E.string rule.matchRule )
        , ( "reply_text", E.string rule.replyText )
        ]


type alias DemoPersona =
    { id : String
    , label : String
    , tag : String
    , businessName : String
    , prompt : String
    , rules : List StaticRule
    , opener : String
    }


type alias Session =
    { tenantId : String
    , email : String
    , name : Maybe String
    , locale : String
    , currency : String
    , destination : String
    , aiReady : Bool
    , safetyStatus : String
    , safetyReason : Maybe String
    }


getBootstrap : (Data Bootstrap -> msg) -> Cmd msg
getBootstrap =
    get "/api/bootstrap" bootstrapDecoder


bootstrapDecoder : Decoder Bootstrap
bootstrapDecoder =
    D.map3 Bootstrap
        (D.field "pricing" pricingDecoder)
        (D.field "demo" demoDecoder)
        (D.field "session" (D.nullable sessionDecoder))


pricingDecoder : Decoder Pricing
pricingDecoder =
    D.oneOf
        [ D.map4 Pricing
            (D.field "min_credits" D.int)
            (D.field "max_credits" D.int)
            (D.field "unit_price_milli" (D.dict D.int))
            (D.field "default_currency" D.string)
        , D.map4
            (\minC maxC cur rates ->
                Pricing minC maxC (Dict.fromList (List.map (\r -> ( r.code, r.unitPriceMilli )) rates)) cur
            )
            (D.field "min_credits" D.int)
            (D.field "max_credits" D.int)
            (D.field "currency" D.string)
            (D.field "currencies"
                (D.list
                    (D.map2 (\c p -> { code = c, unitPriceMilli = p })
                        (D.field "code" D.string)
                        (D.field "unit_price_milli" D.int)
                    )
                )
            )
        , D.map4
            (\minC maxC unit cur ->
                Pricing minC maxC (Dict.singleton cur unit) cur
            )
            (D.field "min_credits" D.int)
            (D.field "max_credits" D.int)
            (D.field "unit_price_milli" D.int)
            (D.field "currency" D.string)
        ]


demoDecoder : Decoder DemoConfig
demoDecoder =
    D.map4 DemoConfig
        (D.field "enabled" D.bool)
        (D.field "max_user_turns" D.int)
        (D.field "idle_timeout_secs" D.int)
        (D.field "personas" (D.list demoPersonaDecoder))


demoPersonaDecoder : Decoder DemoPersona
demoPersonaDecoder =
    D.map7 DemoPersona
        (D.field "id" D.string)
        (D.field "label" D.string)
        (D.field "tag" D.string)
        (D.field "business_name" D.string)
        (D.field "prompt" D.string)
        (withDefault [] (D.field "rules" (D.list staticRuleDecoder)))
        (D.field "opener" D.string)


sessionDecoder : Decoder Session
sessionDecoder =
    D.map7
        (\tenantId email name locale currency destination aiReady ->
            { tenantId = tenantId
            , email = email
            , name = name
            , locale = locale
            , currency = currency
            , destination = destination
            , aiReady = aiReady
            , safetyStatus =
                if aiReady then
                    "approved"

                else
                    "pending"
            , safetyReason = Nothing
            }
        )
        (D.field "tenant_id" D.string)
        (D.field "email" D.string)
        (D.field "name" (D.nullable D.string))
        (D.field "locale" D.string)
        (D.field "currency" D.string)
        (D.field "destination" D.string)
        (D.field "ai_ready" D.bool)
        |> D.andThen
            (\s ->
                D.map2 (\status reason -> { s | safetyStatus = status, safetyReason = reason })
                    (withDefault s.safetyStatus (D.field "safety_status" D.string))
                    (withDefault Nothing (D.field "safety_reason" (D.nullable D.string)))
            )



-- DEMO CHAT


type alias DemoReply =
    { reply : String
    , handedOff : Bool
    , matchedRule : Bool
    }


demoChat :
    { personaId : String
    , businessName : String
    , botPrompt : String
    , rules : List StaticRule
    , history : List { role : String, content : String }
    , message : String
    , handoff : Bool
    }
    -> (Data DemoReply -> msg)
    -> Cmd msg
demoChat args =
    post "/api/demo/chat"
        (E.object
            [ ( "persona_id", E.string args.personaId )
            , ( "business_name", E.string args.businessName )
            , ( "bot_prompt", E.string args.botPrompt )
            , ( "rules", E.list encodeStaticRule args.rules )
            , ( "history"
              , E.list
                    (\m ->
                        E.object
                            [ ( "role", E.string m.role )
                            , ( "content", E.string m.content )
                            ]
                    )
                    args.history
              )
            , ( "message", E.string args.message )
            , ( "handoff", E.bool args.handoff )
            ]
        )
        (D.map3 DemoReply
            (D.field "reply" D.string)
            (D.field "handed_off" D.bool)
            (withDefault False (D.field "matched_rule" D.bool))
        )



-- ACCOUNT


{-| Close the account. Irreversible.

The worker requires the account's own email address echoed back in
`confirm_email`, so a mis-click can't do it. Answers 204 and clears the
session cookie; the app then reloads onto the landing page.

-}
deleteAccount : String -> (Data () -> msg) -> Cmd msg
deleteAccount confirmEmail =
    delete "/api/account"
        (E.object [ ( "confirm_email", E.string confirmEmail ) ])
        (D.succeed ())


{-| End the current session (`DELETE /api/session`).
-}
logout : (Data () -> msg) -> Cmd msg
logout =
    delete "/api/session" (E.object []) (D.succeed ())



-- WIZARD


type alias WizardView =
    { step : String
    , completed : Bool
    , basics : Basics
    , whatsapp : List WhatsAppAccount
    , signup : Maybe MetaSignup
    , creditsBalance : Int
    , pricing : Pricing
    }


type alias Basics =
    { brandName : String
    , contactName : String
    , contactPhone : String
    , entityType : String
    , pan : String
    , gstin : String
    , address : String
    , state : String
    , pin : String
    }


emptyBasics : Basics
emptyBasics =
    { brandName = ""
    , contactName = ""
    , contactPhone = ""
    , entityType = ""
    , pan = ""
    , gstin = ""
    , address = ""
    , state = ""
    , pin = ""
    }


{-| Meta Embedded Signup parameters. `state` is a one-shot nonce, so a fresh
one arrives with every read.
-}
type alias MetaSignup =
    { appId : String
    , configId : String
    , state : String
    }


getWizard : (Data WizardView -> msg) -> Cmd msg
getWizard =
    get "/api/wizard" wizardDecoder


saveBasics : Basics -> (Data WizardView -> msg) -> Cmd msg
saveBasics b =
    put "/api/wizard/basics"
        (E.object
            [ ( "name", E.string b.brandName )
            , ( "contact_name", E.string b.contactName )
            , ( "phone", E.string b.contactPhone )
            , ( "business_type", E.string b.entityType )
            , ( "pan", E.string b.pan )
            , ( "gstin", E.string b.gstin )
            , ( "address", E.string b.address )
            , ( "state", E.string b.state )
            , ( "pincode", E.string b.pin )
            ]
        )
        wizardDecoder


channelsDone : (Data WizardView -> msg) -> Cmd msg
channelsDone =
    post "/api/wizard/channels/done" (E.object []) wizardDecoder


{-| Step backwards. The server refuses a forward jump.
-}
stepWizard : String -> (Data WizardView -> msg) -> Cmd msg
stepWizard to =
    post "/api/wizard/step" (E.object [ ( "to", E.string to ) ]) wizardDecoder


completeWizard : (Data WizardView -> msg) -> Cmd msg
completeWizard =
    post "/api/wizard/complete" (E.object []) wizardDecoder


wizardDecoder : Decoder WizardView
wizardDecoder =
    D.map7 WizardView
        (D.field "step" D.string)
        (D.field "completed" D.bool)
        (D.oneOf [ D.field "business" basicsDecoder, D.field "basics" basicsDecoder ])
        (D.field "whatsapp" (D.list whatsAppDecoder))
        (D.field "signup" (D.nullable signupDecoder))
        (D.oneOf [ D.at [ "launch", "balance" ] D.int, D.field "credits_balance" D.int ])
        (D.oneOf [ D.field "launch" pricingDecoder, D.field "pricing" pricingDecoder ])


basicsDecoder : Decoder Basics
basicsDecoder =
    D.map8 (\bn cn cp et pan g a s -> Basics bn cn cp et pan g a s "")
        (D.oneOf [ D.field "name" D.string, D.field "brand_name" D.string ])
        (D.field "contact_name" D.string)
        (D.oneOf [ D.field "phone" D.string, D.field "contact_phone" D.string ])
        (D.oneOf [ D.field "business_type" D.string, D.field "entity_type" D.string ])
        (D.field "pan" D.string)
        (D.field "gstin" D.string)
        (D.field "address" D.string)
        (D.field "state" D.string)
        |> D.andThen
            (\b ->
                D.map (\p -> { b | pin = p })
                    (D.oneOf [ D.field "pincode" D.string, D.field "pin" D.string ])
            )


signupDecoder : Decoder MetaSignup
signupDecoder =
    D.map3 MetaSignup
        (D.field "app_id" D.string)
        (D.field "config_id" D.string)
        (D.field "state" D.string)



-- WHATSAPP


type alias AccountStats =
    { activeSessions : Int
    , creditsUsed : Int
    , pendingHandovers : Int
    }


emptyAccountStats : AccountStats
emptyAccountStats =
    { activeSessions = 0
    , creditsUsed = 0
    , pendingHandovers = 0
    }


type alias WhatsAppAccount =
    { id : String
    , name : String
    , phoneNumberId : String
    , displayPhoneNumber : String
    , phoneStatus : String
    , reply : ReplyConfig
    , stats : AccountStats
    }


type alias Handover =
    { id : String
    , accountId : String
    , accountName : String
    , displayPhoneNumber : String
    , customerPhone : Maybe String
    , customerName : Maybe String
    , signaledAt : String
    , holdingRepliesSent : Int
    , reason : Maybe String
    }


type alias Conversation =
    { id : String
    , accountId : String
    , accountName : String
    , displayPhoneNumber : String
    , customerPhone : Maybe String
    , customerName : Maybe String
    , status : Maybe String
    , lastInboundAt : String
    , signaledAt : Maybe String
    , holdingRepliesSent : Int
    , reason : Maybe String
    , expired : Bool
    }


type alias ConversationsPage =
    { conversations : List Conversation
    , total : Int
    , limit : Int
    , offset : Int
    , hasMore : Bool
    , pendingHandovers : Int
    }


type alias ReplyConfig =
    { enabled : Bool
    , botPrompt : String
    , rules : List StaticRule
    }


type alias BotPreset =
    { id : String
    , label : String
    , tag : String
    , businessName : String
    , prompt : String
    , rules : List StaticRule
    , opener : String
    }


type alias WhatsAppView =
    { accounts : List WhatsAppAccount
    , signup : Maybe MetaSignup
    , botPresets : List BotPreset
    }


getWhatsApp : (Data WhatsAppView -> msg) -> Cmd msg
getWhatsApp =
    get "/api/whatsapp"
        (D.map3 WhatsAppView
            (D.field "accounts" (D.list whatsAppDecoder))
            (D.field "signup" (D.nullable signupDecoder))
            (D.field "bot_presets" (D.list botPresetDecoder))
        )


botPresetDecoder : Decoder BotPreset
botPresetDecoder =
    D.map7 BotPreset
        (D.field "id" D.string)
        (D.field "label" D.string)
        (D.field "tag" D.string)
        (withDefault "" (D.field "business_name" D.string))
        (D.field "prompt" D.string)
        (withDefault [] (D.field "rules" (D.list staticRuleDecoder)))
        (withDefault "" (D.field "opener" D.string))


updateWhatsApp :
    String
    -> { name : String, enabled : Bool, botPrompt : String, rules : List StaticRule }
    -> (Data WhatsAppAccount -> msg)
    -> Cmd msg
updateWhatsApp id args =
    put ("/api/whatsapp/" ++ id)
        (E.object
            [ ( "name", E.string args.name )
            , ( "enabled", E.bool args.enabled )
            , ( "bot_prompt", E.string args.botPrompt )
            , ( "rules", E.list encodeStaticRule args.rules )
            ]
        )
        whatsAppDecoder


deleteWhatsApp : String -> (Data () -> msg) -> Cmd msg
deleteWhatsApp id =
    delete ("/api/whatsapp/" ++ id) (E.object []) (D.succeed ())


requestWhatsAppCode : String -> String -> (Data Bool -> msg) -> Cmd msg
requestWhatsAppCode id codeMethod =
    post ("/api/whatsapp/" ++ id ++ "/request-code")
        (E.object [ ( "code_method", E.string codeMethod ) ])
        (D.oneOf [ D.field "auto_activated" D.bool, D.succeed False ])


verifyWhatsAppCode : String -> String -> (Data () -> msg) -> Cmd msg
verifyWhatsAppCode id code =
    post ("/api/whatsapp/" ++ id ++ "/verify-code")
        (E.object [ ( "code", E.string code ) ])
        (D.succeed ())


registerWhatsAppNumber : String -> (Data () -> msg) -> Cmd msg
registerWhatsAppNumber id =
    post ("/api/whatsapp/" ++ id ++ "/register")
        (E.object [])
        (D.succeed ())


whatsAppDecoder : Decoder WhatsAppAccount
whatsAppDecoder =
    D.map7 WhatsAppAccount
        (D.field "id" D.string)
        (D.field "name" D.string)
        (D.field "phone_number_id" D.string)
        (D.oneOf [ D.field "display_phone_number" D.string, D.field "phone_number" D.string ])
        (D.oneOf [ D.field "phone_status" D.string, D.succeed "connected" ])
        (D.field "reply" replyDecoder)
        (withDefault emptyAccountStats (D.field "stats" accountStatsDecoder))


accountStatsDecoder : Decoder AccountStats
accountStatsDecoder =
    D.map3 AccountStats
        (withDefault 0 (D.field "active_sessions" D.int))
        (withDefault 0 (D.field "credits_used" D.int))
        (withDefault 0 (D.field "pending_handovers" D.int))


getConversations :
    { limit : Int, offset : Int, includeExpired : Bool }
    -> (Data ConversationsPage -> msg)
    -> Cmd msg
getConversations opts =
    let
        inc =
            if opts.includeExpired then
                "true"

            else
                "false"

        url =
            "/api/whatsapp/conversations?limit="
                ++ String.fromInt opts.limit
                ++ "&offset="
                ++ String.fromInt opts.offset
                ++ "&include_expired="
                ++ inc
    in
    get url conversationsPageDecoder


resolveConversation : String -> (Data () -> msg) -> Cmd msg
resolveConversation id =
    post ("/api/whatsapp/conversations/" ++ id ++ "/resolve")
        (E.object [])
        (D.succeed ())


conversationsPageDecoder : Decoder ConversationsPage
conversationsPageDecoder =
    D.map6 ConversationsPage
        (D.field "conversations" (D.list conversationItemDecoder))
        (withDefault 0 (D.field "total" D.int))
        (withDefault 20 (D.field "limit" D.int))
        (withDefault 0 (D.field "offset" D.int))
        (withDefault False (D.field "has_more" D.bool))
        (withDefault 0 (D.field "pending_handovers" D.int))


conversationItemDecoder : Decoder Conversation
conversationItemDecoder =
    D.map8
        (\id accountId accountName displayPhone customerPhone customerName status lastInboundAt ->
            \signaledAt holdingRepliesSent reason expired ->
                { id = id
                , accountId = accountId
                , accountName = accountName
                , displayPhoneNumber = displayPhone
                , customerPhone = customerPhone
                , customerName = customerName
                , status = status
                , lastInboundAt = lastInboundAt
                , signaledAt = signaledAt
                , holdingRepliesSent = holdingRepliesSent
                , reason = reason
                , expired = expired
                }
        )
        (D.field "id" D.string)
        (D.field "account_id" D.string)
        (withDefault "" (D.field "account_name" D.string))
        (withDefault "" (D.field "display_phone_number" D.string))
        (withDefault Nothing (D.field "customer_phone" (D.nullable D.string)))
        (withDefault Nothing (D.field "customer_name" (D.nullable D.string)))
        (withDefault Nothing (D.field "status" (D.nullable D.string)))
        (withDefault "" (D.field "last_inbound_at" D.string))
        |> D.andThen
            (\build ->
                D.map4 build
                    (withDefault Nothing (D.field "signaled_at" (D.nullable D.string)))
                    (withDefault 0 (D.field "holding_replies_sent" D.int))
                    (withDefault Nothing (D.field "reason" (D.nullable D.string)))
                    (withDefault False (D.field "expired" D.bool))
            )


getHandovers : (Data (List Handover) -> msg) -> Cmd msg
getHandovers =
    get "/api/whatsapp/handovers"
        (D.field "handovers" (D.list handoverDecoder))


resolveHandover : String -> (Data () -> msg) -> Cmd msg
resolveHandover id =
    post ("/api/whatsapp/handovers/" ++ id ++ "/resolve")
        (E.object [])
        (D.succeed ())


handoverDecoder : Decoder Handover
handoverDecoder =
    D.map8
        (\id accountId accountName displayPhone customerPhone customerName signaledAt holdingRepliesSent ->
            \reason ->
                { id = id
                , accountId = accountId
                , accountName = accountName
                , displayPhoneNumber = displayPhone
                , customerPhone = customerPhone
                , customerName = customerName
                , signaledAt = signaledAt
                , holdingRepliesSent = holdingRepliesSent
                , reason = reason
                }
        )
        (D.field "id" D.string)
        (D.field "account_id" D.string)
        (withDefault "" (D.field "account_name" D.string))
        (withDefault "" (D.field "display_phone_number" D.string))
        (withDefault Nothing (D.field "customer_phone" (D.nullable D.string)))
        (withDefault Nothing (D.field "customer_name" (D.nullable D.string)))
        (withDefault "" (D.field "signaled_at" D.string))
        (withDefault 0 (D.field "holding_replies_sent" D.int))
        |> D.andThen
            (\build ->
                D.map build (withDefault Nothing (D.field "reason" (D.nullable D.string)))
            )


replyDecoder : Decoder ReplyConfig
replyDecoder =
    D.map3 ReplyConfig
        (D.field "enabled" D.bool)
        (D.field "bot_prompt" D.string)
        (withDefault [] (D.field "rules" (D.list staticRuleDecoder)))



-- BILLING


type alias BillingView =
    { balance : Int
    , repliesUsed : Int
    , metered : Bool
    , currency : String
    , pricing : Pricing
    , ledger : List CreditEntry
    }


type alias CreditEntry =
    { id : String
    , amount : Int
    , totalMinor : Int
    , currency : String
    , source : String
    , expiresAt : Maybe String
    , grantedAt : String
    }


{-| Razorpay checkout parameters. `keyId` is the publishable key; the secret
never leaves the worker.
-}
type alias Order =
    { orderId : String
    , amount : Int
    , currency : String
    , keyId : String
    , credits : Int
    }


getBilling : (Data BillingView -> msg) -> Cmd msg
getBilling =
    get "/api/billing" billingDecoder


startCheckout : Int -> (Data Order -> msg) -> Cmd msg
startCheckout credits =
    post "/api/billing/checkout"
        (E.object [ ( "credits", E.int credits ) ])
        (orderDecoder credits)


orderDecoder : Int -> Decoder Order
orderDecoder fallbackCredits =
    D.map5 Order
        (D.field "order_id" D.string)
        (D.field "amount" D.int)
        (D.field "currency" D.string)
        (D.field "key_id" D.string)
        (withDefault fallbackCredits (D.field "credits" D.int))


billingDecoder : Decoder BillingView
billingDecoder =
    D.map6 BillingView
        (D.field "balance" D.int)
        (D.field "replies_used" D.int)
        (D.field "metered" D.bool)
        (D.field "currency" D.string)
        (D.field "pricing" pricingDecoder)
        (D.field "ledger" (D.list creditDecoder))


creditDecoder : Decoder CreditEntry
creditDecoder =
    D.map7 CreditEntry
        (withDefault "credit-0" (D.field "id" D.string))
        (D.field "amount" D.int)
        (withDefault 0 (D.field "total_minor" D.int))
        (withDefault "INR" (D.field "currency" D.string))
        (D.field "source" D.string)
        (withDefault Nothing (D.field "expires_at" (D.nullable D.string)))
        (withDefault "" (D.field "granted_at" D.string))



-- SETTINGS


type alias SettingsView =
    { email : String
    , conversation : ConversationSettings
    , notifications : NotificationSettings
    , locale : String
    , currency : String
    }


{-| Start a logged-out Meta Embedded Signup flow to sign in or create an account.
-}
startWhatsAppLogin : (Data MetaSignup -> msg) -> Cmd msg
startWhatsAppLogin =
    post "/auth/whatsapp/start" (E.object []) signupDecoder


type alias NotificationSettings =
    { enabled : Bool
    , handoffEmail : Bool
    , emails : List String
    , handoffWhatsapp : Bool
    , whatsappPhones : List String
    , handoffWebPush : Bool
    , whatsappNotifyAvailable : Bool
    }


type alias ConversationSettings =
    { idleGapMins : Maybe Int
    , handoffCooldownMins : Maybe Int
    , maxHistoryMessages : Maybe Int
    , defaults : ConversationBounds
    , min : ConversationBounds
    , max : ConversationBounds
    }


type alias ConversationBounds =
    { idleGapMins : Int
    , handoffCooldownMins : Int
    , maxHistoryMessages : Int
    }


defaultBounds : ConversationBounds
defaultBounds =
    { idleGapMins = 60
    , handoffCooldownMins = 60
    , maxHistoryMessages = 20
    }


defaultMinBounds : ConversationBounds
defaultMinBounds =
    { idleGapMins = 5
    , handoffCooldownMins = 5
    , maxHistoryMessages = 4
    }


defaultMaxBounds : ConversationBounds
defaultMaxBounds =
    { idleGapMins = 1440
    , handoffCooldownMins = 1440
    , maxHistoryMessages = 50
    }


getSettings : (Data SettingsView -> msg) -> Cmd msg
getSettings =
    get "/api/settings" settingsDecoder


saveConversation : ConversationSettings -> (Data SettingsView -> msg) -> Cmd msg
saveConversation conversation =
    put "/api/settings"
        (E.object
            [ ( "conversation"
              , E.object
                    [ ( "idle_gap_mins", maybeInt conversation.idleGapMins )
                    , ( "handoff_cooldown_mins", maybeInt conversation.handoffCooldownMins )
                    , ( "max_history_messages", maybeInt conversation.maxHistoryMessages )
                    ]
              )
            ]
        )
        settingsDecoder


saveNotifications :
    { enabled : Bool
    , handoffEmail : Bool
    , emails : List String
    , handoffWhatsapp : Bool
    , whatsappPhones : List String
    , handoffWebPush : Bool
    }
    -> (Data SettingsView -> msg)
    -> Cmd msg
saveNotifications notifications =
    put "/api/settings"
        (E.object
            [ ( "notifications"
              , E.object
                    [ ( "enabled", E.bool notifications.enabled )
                    , ( "handoff_email", E.bool notifications.handoffEmail )
                    , ( "emails", E.list E.string notifications.emails )
                    , ( "handoff_whatsapp", E.bool notifications.handoffWhatsapp )
                    , ( "whatsapp_phones", E.list E.string notifications.whatsappPhones )
                    , ( "handoff_web_push", E.bool notifications.handoffWebPush )
                    ]
              )
            ]
        )
        settingsDecoder


saveEmail : String -> (Data SettingsView -> msg) -> Cmd msg
saveEmail email =
    put "/api/settings"
        (E.object [ ( "email", E.string email ) ])
        settingsDecoder


saveLocale : { locale : String, currency : String } -> (Data SettingsView -> msg) -> Cmd msg
saveLocale fields =
    put "/api/settings"
        (E.object
            [ ( "locale", E.string fields.locale )
            , ( "currency", E.string fields.currency )
            ]
        )
        settingsDecoder


maybeInt : Maybe Int -> E.Value
maybeInt =
    Maybe.map E.int >> Maybe.withDefault E.null


settingsDecoder : Decoder SettingsView
settingsDecoder =
    D.map5 SettingsView
        (withDefault "" (D.field "email" D.string))
        (D.field "conversation" conversationDecoder)
        (D.field "notifications" notificationsDecoder)
        (D.field "locale" D.string)
        (D.field "currency" D.string)


notificationsDecoder : Decoder NotificationSettings
notificationsDecoder =
    D.map7 NotificationSettings
        (withDefault True (D.field "enabled" D.bool))
        (D.field "handoff_email" D.bool)
        (withDefault [] (D.field "emails" (D.list D.string)))
        (withDefault False (D.field "handoff_whatsapp" D.bool))
        (withDefault [] (D.field "whatsapp_phones" (D.list D.string)))
        (withDefault True (D.field "handoff_web_push" D.bool))
        (withDefault False (D.field "whatsapp_notify_available" D.bool))


conversationDecoder : Decoder ConversationSettings
conversationDecoder =
    D.map6 ConversationSettings
        (D.field "idle_gap_mins" (D.nullable D.int))
        (D.field "handoff_cooldown_mins" (D.nullable D.int))
        (D.field "max_history_messages" (D.nullable D.int))
        (withDefault defaultBounds (D.field "defaults" boundsDecoder))
        (withDefault defaultMinBounds (D.field "min" boundsDecoder))
        (withDefault defaultMaxBounds (D.field "max" boundsDecoder))


boundsDecoder : Decoder ConversationBounds
boundsDecoder =
    D.map3 ConversationBounds
        (D.field "idle_gap_mins" D.int)
        (D.field "handoff_cooldown_mins" D.int)
        (D.field "max_history_messages" D.int)



-- HELPERS


withDefault : a -> Decoder a -> Decoder a
withDefault fallback decoder =
    D.oneOf [ decoder, D.succeed fallback ]
