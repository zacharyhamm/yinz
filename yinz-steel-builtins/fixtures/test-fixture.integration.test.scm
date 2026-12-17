(require "./testing/common.scm")

(test "SDK fixture renders its configured label and size" (lambda ()
  (s-start)
  (test-wait-for-text "yinz-test>")
  (s-load "yinz:test-fixture" (hash "configuration" (hash "label" "sdk-driver-782")))
  (test-wait-for "SDK pane and rendered dimensions" (lambda ()
    (t-any (lambda (pane)
      (and (equal? (t-get pane "plugin_url" #f) "yinz:test-fixture")
           (string-contains? (s-screen)
             (string-append "sdk-driver-782: ("
               (number->string (hash-ref pane "pane_content_rows")) "x"
               (number->string (hash-ref pane "pane_content_columns")) ")"))))
      (s-panes))))))
