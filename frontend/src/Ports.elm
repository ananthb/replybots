port module Ports exposing
    ( MetaSignupOutcome(..)
    , PaymentOutcome
    , TenantEvent
    , connectEvents
    , decodeMetaSignupOutcome
    , decodeTenantEvent
    , incomingEvent
    , maybePromptNotificationPermission
    , metaSignupOutcome
    , notificationPermissionChanged
    , openCheckout
    , openMetaSignup
    , paymentOutcome
    , requestNotificationPermission
    , showBrowserNotification
    )

{-| The only JavaScript this app talks to.

Razorpay's checkout and Meta's Embedded Signup are hosted modals opened by
their own SDKs — there is no redirect-only flow to use instead, so they use
ports. The glue lives in `public/boot.js`.

Everything else the app needs comes from `/api/*`. Notably **not** here:

  - Money formatting. `Format` does it in pure Elm, because `view` can't wait
    for a port round-trip.
  - The session. It's an `HttpOnly` cookie the browser attaches itself, so
    there is nothing for JavaScript to read or hand over.

-}

import Json.Decode as D
import Json.Encode as E


{-| Hand Razorpay an order and let it take over the screen.

The worker created the order; `key_id` is the publishable key. Success or
failure comes back through [`paymentOutcome`].

-}
port openCheckout : E.Value -> Cmd msg


{-| What Razorpay reported.

`signature` is empty on a dismissal or failure. Credits are granted by the
Razorpay webhook (`POST /api/billing/webhook`).

-}
type alias PaymentOutcome =
    { orderId : String
    , paymentId : String
    , signature : String
    , error : String
    }


port paymentOutcome : (PaymentOutcome -> msg) -> Sub msg


{-| Launch Meta's JS SDK popup for either returning-user sign-in (`mode = "login"`)
or WhatsApp Business Embedded Signup (`mode = "signup"`).

Success, cancellation, or error comes back through [`metaSignupOutcome`].

-}
port openMetaSignup : { appId : String, configId : String, state : String, mode : String } -> Cmd msg


port metaSignupOutcome : (E.Value -> msg) -> Sub msg


{-| Browser notifications for incoming customer conversations and handovers.
-}
port requestNotificationPermission : () -> Cmd msg


port maybePromptNotificationPermission : () -> Cmd msg


port notificationPermissionChanged : (String -> msg) -> Sub msg


port showBrowserNotification : { title : String, body : String, tag : String, url : String } -> Cmd msg


{-| Real-time WebSocket stream (`/api/events`) backed by `TenantEventsDO`.
-}
port connectEvents : Bool -> Cmd msg


port incomingEvent : (E.Value -> msg) -> Sub msg


type alias TenantEvent =
    { kind : String
    , conversationId : String
    , accountId : String
    , customer : String
    , bot : String
    , at : String
    }


decodeTenantEvent : E.Value -> Maybe TenantEvent
decodeTenantEvent value =
    D.decodeValue tenantEventDecoder value |> Result.toMaybe


tenantEventDecoder : D.Decoder TenantEvent
tenantEventDecoder =
    D.map6 TenantEvent
        (D.field "kind" D.string)
        (D.oneOf [ D.field "conversation_id" D.string, D.succeed "" ])
        (D.oneOf [ D.field "account_id" D.string, D.succeed "" ])
        (D.oneOf [ D.field "customer" D.string, D.succeed "" ])
        (D.oneOf [ D.field "bot" D.string, D.succeed "" ])
        (D.oneOf [ D.field "at" D.string, D.succeed "" ])


type MetaSignupOutcome
    = MetaSignupOk
    | MetaSignupCancelled
    | MetaSignupError String


decodeMetaSignupOutcome : E.Value -> MetaSignupOutcome
decodeMetaSignupOutcome value =
    case D.decodeValue outcomeDecoder value of
        Ok outcome ->
            outcome

        Err _ ->
            MetaSignupError "Could not read WhatsApp signup result."


outcomeDecoder : D.Decoder MetaSignupOutcome
outcomeDecoder =
    D.field "status" D.string
        |> D.andThen
            (\status ->
                case status of
                    "ok" ->
                        D.succeed MetaSignupOk

                    "cancelled" ->
                        D.succeed MetaSignupCancelled

                    _ ->
                        D.oneOf
                            [ D.field "message" D.string |> D.map MetaSignupError
                            , D.succeed (MetaSignupError "WhatsApp signup failed. Please try again.")
                            ]
            )
