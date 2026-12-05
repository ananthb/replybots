module DashboardTests exposing (suite)

import Expect
import Page.Dashboard exposing (hasNotificationEmail, isValidEmail)
import Test exposing (Test, describe, test)


suite : Test
suite =
    describe "Page.Dashboard email validation"
        [ describe "isValidEmail"
            [ test "accepts standard email addresses" <|
                \_ ->
                    isValidEmail "ops@example.com"
                        |> Expect.equal True
            , test "trims surrounding whitespace" <|
                \_ ->
                    isValidEmail "  ops@example.com  "
                        |> Expect.equal True
            , test "rejects empty and whitespace-only strings" <|
                \_ ->
                    [ "", "   ", "\t\n" ]
                        |> List.any isValidEmail
                        |> Expect.equal False
            , test "rejects missing at-sign" <|
                \_ ->
                    isValidEmail "not-an-email"
                        |> Expect.equal False
            , test "rejects multiple at-signs" <|
                \_ ->
                    isValidEmail "a@b@example.com"
                        |> Expect.equal False
            , test "rejects empty local part" <|
                \_ ->
                    isValidEmail "@example.com"
                        |> Expect.equal False
            , test "rejects domain without dot" <|
                \_ ->
                    isValidEmail "ops@localhost"
                        |> Expect.equal False
            , test "rejects domain starting or ending with dot" <|
                \_ ->
                    [ "ops@.example.com", "ops@example.com." ]
                        |> List.any isValidEmail
                        |> Expect.equal False
            , test "rejects consecutive dots" <|
                \_ ->
                    [ "ops@example..com", "ops..team@example.com" ]
                        |> List.any isValidEmail
                        |> Expect.equal False
            , test "rejects internal whitespace" <|
                \_ ->
                    [ "ops team@example.com", "ops@exam ple.com" ]
                        |> List.any isValidEmail
                        |> Expect.equal False
            , test "rejects addresses longer than 254 characters" <|
                \_ ->
                    isValidEmail (String.repeat 250 "a" ++ "@b.co")
                        |> Expect.equal False
            ]
        , describe "hasNotificationEmail"
            [ test "is False for empty or invalid-only lists" <|
                \_ ->
                    hasNotificationEmail [ "", "not-an-email", "ops@localhost" ]
                        |> Expect.equal False
            , test "is True when at least one valid email is present" <|
                \_ ->
                    hasNotificationEmail [ "not-an-email", "ops@example.com" ]
                        |> Expect.equal True
            ]
        ]
