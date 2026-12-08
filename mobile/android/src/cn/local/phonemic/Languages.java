package cn.local.phonemic;

import android.app.Activity;
import android.app.LocaleManager;
import android.content.Context;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.os.Build;
import android.os.LocaleList;

import java.util.Locale;

final class Languages {
    static final String SYSTEM = "";
    static final String CHINESE = "zh-Hans";
    static final String ENGLISH = "en";
    private static final String SETTINGS = "PhoneMic";
    private static final String KEY = "language";

    private Languages() {}

    static Context apply(Context context) {
        if (Build.VERSION.SDK_INT >= 33) return context;
        String language = preference(context);
        if (language.isEmpty()) return context;
        Configuration configuration = new Configuration(context.getResources().getConfiguration());
        configuration.setLocale(Locale.forLanguageTag(language));
        return context.createConfigurationContext(configuration);
    }

    static Resources resources(Context context) {
        return apply(context).getResources();
    }

    static String preference(Context context) {
        if (Build.VERSION.SDK_INT >= 33) {
            LocaleList locales = context.getSystemService(LocaleManager.class).getApplicationLocales();
            if (locales.isEmpty()) return SYSTEM;
            return "zh".equals(locales.get(0).getLanguage()) ? CHINESE : ENGLISH;
        }
        return context.getSharedPreferences(SETTINGS, Context.MODE_PRIVATE).getString(KEY, SYSTEM);
    }

    static void choose(Activity activity, String language) {
        if (language.equals(preference(activity))) return;
        if (Build.VERSION.SDK_INT >= 33) {
            activity.getSystemService(LocaleManager.class).setApplicationLocales(LocaleList.forLanguageTags(language));
        } else {
            activity.getSharedPreferences(SETTINGS, Context.MODE_PRIVATE).edit().putString(KEY, language).apply();
            activity.recreate();
        }
    }
}
