;; Plugin-section fixture: the standard app with registered sections, used by
;; web-app.test.scm, yinz-integration-tests' web tests and the browser suite.
;; It registers the maximum of eight sections. Six fillers with 32-character
;; labels exercise the desktop command bar at its narrowest width.
(define (filler n)
  (yinz-web-agent-section (string-append "filler-" (number->string n))
    (hash "label" (string-append "Fixture section with long name " (number->string n))
      "module" "/static/plugins/fixture/main.js")))
(define (load configuration)
  (yinz-then (yinz-wait-for-permissions '("RunCommands")) (lambda (_)
      (yinz-web-agent-app configuration)
      (yinz-web-assets "/static/plugins/fixture/" "static/web-sections")
      (yinz-web-agent-section "fixture" (hash "label" "Fixture" "module" "/static/plugins/fixture/main.js"))
      (yinz-web-agent-section "fixture-broken"
        (hash "label" "Broken fixture" "module" "/static/plugins/fixture/broken.js"))
      ;; The last registration publishes the final bootstrap; tests wait for "filler-8".
      (for-each filler '(3 4 5 6 7 8))
      #f)))
;; Authenticated like every /api route: the native listener requires a bearer.
(yinz-web-route "GET" "/api/fixture-section/status" (lambda (request)
    (yinz-web-json (hash "label" (hash-ref (hash-ref request "auth") "label")))))
