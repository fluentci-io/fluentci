(ns fluentci.flow
  "Deferred typed-component pipelines, compatible with thread-first composition."
  (:refer-clojure :exclude [map run!]))

;; The component bundler resolves this import after ClojureScript compilation.
(def ^:private runtime (js/require "fluentci:pipeline"))
(defn pipeline [name] (.pipeline runtime name))
(defn workdir [pipeline path] (.workdir runtime pipeline path))
(defn env [pipeline key value] (.env runtime pipeline key value))
(defn exec [pipeline argv] (.exec runtime pipeline (clj->js argv)))
(defn map [pipeline project] (.map runtime pipeline (fn [value] (clj->js (project (js->clj value :keywordize-keys true))))))
(defn ensuring [pipeline cleanup] (.ensuring runtime pipeline (fn [_] (cleanup))))
(defn run! [pipeline] (js->clj (.run runtime pipeline) :keywordize-keys true))
