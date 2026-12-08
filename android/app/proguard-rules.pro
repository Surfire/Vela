-keep class app.vela.android.transport.VelaNativeClient { *; }
-keep interface app.vela.android.transport.VelaNativeCallback { *; }
-keep class app.vela.android.transport.VelaNativeCallback { *; }
-keep class * implements app.vela.android.transport.VelaNativeCallback { *; }

-keep class app.vela.android.transport.VelaRfbClient { *; }
-keep interface app.vela.android.transport.VelaRfbCallback { *; }
-keep class app.vela.android.transport.VelaRfbCallback { *; }
-keep class * implements app.vela.android.transport.VelaRfbCallback { *; }

-keep class app.vela.android.audio.VelaNativeAudio { *; }
